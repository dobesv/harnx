# Plan review in harnx-review (local mode)

**Summary:** Let `harnx-review` (local mode) open a `cid:plan:` plan, show its Markdown items and attachments, collect comments, and deliver them to the linking agent session. Added post-merge follow-up fixes and shared feedback pagination for both plan and diff reviews.

**Issue:** `dobesv/harnx#3517` (deferred follow-up: `dobesv/harnx#3518`)

## Summary
`harnx-review` originally reviewed git diffs only. This work lets a user review a harnx plan (`cid:plan:` index, tasks and notes) and its attachments in the same local-mode review UI, leave comments, and submit them to the agent session that sent the review link. The existing comment, submit, delivery and reply/resolve pipeline is reused; plan content is read directly from NATS through `harnx-blob-store`. Planners (Daedalus) get the tool so users can mark up plans before execution.

Follow-up work on `dobesv/plan-review-followups` adds CodeRabbit post-merge fixes (delivery fencing, 409/idempotency/fragment-link/preview-refresh invariants) and shared bounded pagination (`reviews_feedback` and HTTP feedback endpoints) for both plan and diff reviews while removing agent-facing browser fallback prompts.

## Context

### Goals and Non-Goals
- **G1**: In local mode (`harnx-review --local-mode`), an agent can create a plan review for a `cid:plan:<agent>/<session>/<slug>` URL and get a loopback browser URL to give the user.
- **G2**: The plan review page lists the plan index, tasks, notes and attachments referenced from them. Markdown items can be shown as source (with line numbers) or rendered.
- **G3**: Users can add line-range comments on the Markdown source of any plan item, and item-level comments on a whole item.
- **G4**: Users can add whole-attachment comments on attachments. HTML attachments are previewed in a sandboxed iframe with no scripts and no same-origin access. Raster image attachments (the `cid.rs` allowlist, no SVG) are shown inline; other types show metadata only. All get whole-attachment threads.
- **G5**: Submitting delivers the selected comments (best effort, 64 KiB cap) to the session(s) that linked the plan for the current generation, through `harnx-session-delivery`, the same way commit reviews are delivered. The agent can answer with `reviews_reply` and `reviews_resolve`, and paginate large submitted feedback via `reviews_feedback`.
- **G6**: Comments record the item revision they were made against. When the item has changed since, the UI shows an "item changed since comment" flag; comments are not re-anchored automatically.
- **G7**: Hosted mode rejects plan review: the tool returns an error and the plan HTTP routes are not served outside local mode.
- **NG1**: No reviewing of plans stored as git blobs/orphan commits (`#3518`). Plan content comes through a small internal abstraction (`PlanSource`) so a git-backed source can be added later.
- **NG2**: No line comments on HTML attachment source, and no click-to-pin comments on rendered mockups.
- **NG3**: No editing plans from the review UI. No new transport for feedback.
- **NG4**: No hosted-mode access model mapping GitHub identities to harnx session owners.

### Decisions and Design
- **U1**: Plan review is local mode only for v1. Git blob/orphan-commit review is deferred to `#3518`.
- **U2**: HTML attachments get whole-attachment comments only; line comments on attachment source are deferred.
- **A1**: Dedicated `ReviewTarget::Plan { plan_url: String }` variant, where `plan_url` is the canonical plan index URL (`cid:plan:<agent>/<session>/<slug>`, no `/tasks/` or `/notes/` suffix).
- **A2**: Plan content comes through `PlanSource` (`NatsPlanSource` via `harnx-blob-store`).
- **A3a**: Each reviewable item's source is the exact stored record content returned by `harnx_blob_store::plans::get_document` (front matter included), and its revision is that record's KV revision. Line numbers are 1-based over that content. Rendered view strips front matter. Comment creation validates item revision (409 `plan_item_changed` if stale) and derives `PlanQuote { start, end, text }` server-side.
- **A3**: Backward-compatible schema: `ReviewDoc.repository` becomes `Option<Repository>`; `CommentAnchor` uses `#[serde(untagged)]` `AnchorLocation::{Git, Plan}` so existing git records deserialize unchanged.
- **A4**: Separate KV key namespaces (`p.<sha256(target)>`, `p.<sha256(target)>.s.<storage_key>`, `v.p.<sha256(target)>...`). Hash JSON only after `Value::sort_all_objects()`. No viewed/SSE tracking for plans; explicit Refresh and reload after mutations.
- **A5 / A5a**: `reviews_link_plan { plan_url }` validates the URL, checks plan existence, opens/reuses the review doc, captures caller route, writes a registration, and returns `{ plan_url, url, generation }`. Submit fans out to all current-generation registrations.
- **A6**: `reviews_reply` and `reviews_resolve` accept either `{ repo_id, head_sha }` or `{ plan_url }` (flat optional fields, `additionalProperties: false`, runtime exclusivity check).
- **A7**: Submit on a `Plan` target delivers a prompt with plan header, per-comment item URL, revision (and changed/deleted status), line range or whole-item/attachment marker, quote, body, and `reviews_reply`/`reviews_resolve` instructions, using a plan-specific deterministic admission ID and 64 KiB cap with bounded fallback.
- **A8**: Local-mode authorization: browser plan routes serve only linked plans and attachments referenced from that plan's items (no generic `cid:` reads).
- **A9**: HTML attachments are served from `/api/plans/{plan}/attachment` with `harnx-serve` sandbox CSP (`frame-ancestors 'self'`, `X-Frame-Options: SAMEORIGIN` on preview route only; `DENY` everywhere else) and framed in `<iframe sandbox>` without `allow-scripts` or `allow-same-origin`. Size bound: 8 MiB (`PLAN_ATTACHMENT_BYTES`).
- **A10**: Separate `PlanWorkspace.tsx` component reusing `CommentThread` and `SubmitBar`, `react-markdown` + `remark-gfm` with raw HTML disabled and no `<img>` mounting in Markdown.
- **A11**: Daedalus receives `reviews_link_plan`, `reviews_reply`, `reviews_resolve`, and `reviews_feedback`, gated via `selectattr` in `packages/pantheon/agents/daedalus.md`.
- **A13**: Plan capability wired only in local mode (`LocalRuntime::router` and `run_local`). `/plans/<encoded>` uses single `encodeURIComponent` / single decode preserving `%2F`.
- **A12**: Mixed-version caveat: older binaries fail to deserialize `plan` records (documented).

Visual: [Plan review page mockup](visual-b9756446053911150726835683a1baf9b10853740e64b0e78919d1362058918c.html).

## Tasks
- [x] **T1: Plan target, schema and plan content source (backend)** (`completed`)
  - Added `ReviewTarget::Plan`, backward-compatible `ReviewDoc`/`CommentAnchor` serde, `p.` key namespaces, and `PlanSource`/`NatsPlanSource` over `harnx-blob-store`.
- [x] **T2: Plan HTTP API (local mode only)** (`completed`)
  - Added local-only `/plans/{plan}`, `/api/plans/{plan}`, `/api/plans/{plan}/attachment`, and comment/reply/complete/submit routes with server-side anchor/quote checks, sandbox CSP, and framing exception.
- [x] **T3: Tools, registration and delivery for plans** (`completed`)
  - Added `reviews_link_plan`, extended `reviews_reply`/`reviews_resolve` to accept `plan_url`, and added `Delivery::deliver_plan` with admission IDs and 64 KiB fallback.
- [x] **T4: review-web plan review page** (`completed`)
  - Added `PlanWorkspace`, `PlanSidebar`, `PlanMarkdown`, route dispatch in `App.tsx`, `SubmitBar` plan wording, `local_plan_fixture`, and Playwright E2E coverage.
- [x] **T5: Agent prompts, docs and changeset** (`completed`)
  - Updated `daedalus.md`, `shared/plan-review-feedback.md`, `shared/review-feedback-reviews.md`, `docs/deployment/review.md`, `crates/harnx-review/README.md`, runtime prompt/config tests, and changeset.
- [x] **Paginate submitted feedback for plans and diffs** (`COMPLETED`)
  - Replaced branch-only plan reader with shared bounded submitted-feedback projection and pager (`reviews_feedback` native tool, `GET /api/plans/{plan}/feedback`, and machine diff feedback pagination), updated `harnx-review-client.py` / `review_comments.yaml` / `wait-review-channel.sh`, removed all agent-facing browser fallback prompts, and preserved prior branch delivery-fence and frontend invariants.

## Decisions and learnings
- **Base PR #3527 & review hardening**: The core local-mode plan review implementation landed on `main` in `#3527`. Post-merge follow-up work on `dobesv/plan-review-followups` carried forward CodeRabbit follow-ups:
  - **Delivery ordering fence** (`src/delivery/fence.rs`): Per-target async lock and revision fence (`Fence::reserve` held before item lookups through delivery) serialize sends and drop stale older revisions across generations, recording delivered revisions only when delivery reaches a session log.
  - **Link scanning & security**: `plan_source/links.rs` enforces token boundaries and CommonMark reference-definition limits (`<= 3` leading spaces, `<= 999` char labels) in linear time. Plan pages send `Content-Security-Policy: img-src 'self' data: blob:`, and `PlanMarkdown` avoids mounting `<img>` so SPA transitions from commit pages cannot bypass CSP.
  - **Attachment classification**: `NatsPlanSource::attachment_info` distinguishes `Missing` (`404 attachment_missing`) from `Unavailable` (`503 attachment_unavailable` on missing bucket, broker error, or 5s timeout).
  - **Frontend invariants**: `PlanMarkdown` resolves `#fragment` links against `window.location.href` (`resolveFragmentHref`) so `<base href>` does not redirect footnotes to review home. `PlanWorkspace` retains `planPayload` in `unsettledKeys` so unsettled create retries replay original `revision`, `lines`, and `Idempotency-Key`; `SubmitConflictState` pins `generation` alongside `revision`; attachment `<iframe>`/`<img>` elements key on `refreshNonce` for explicit Refresh reloads; and `planLoadSeqRef` + `readBusyTokenRef` prevent out-of-order reloads or epoch bumps from leaving UI state stuck.
- **Shared feedback pagination (plans and diffs)**:
  - Implemented shared submitted-only projection and bounded pager in `crates/harnx-review/src/reviews/feedback.rs` backing both `reviews_feedback` (accepting either `plan_url` or `repo_id` + `head_sha`) and HTTP endpoints (`GET /api/plans/{plan}/feedback` in local mode and machine diff feedback GET).
  - Small diff reads retain their existing structured response (plus `revision`); oversized reads or explicit `byte_offset=0` return `<= 32 KiB` serialized `submitted_review_json` pages covering all metadata and comment/reply bodies, including single threads exceeding 64 KiB.
  - Continuation pins `generation` and the review document's raw KV `revision`. No historical snapshots are retained: any KV write (including private draft edits or idempotency updates) advances `revision` and returns `409 feedback_changed`, instructing callers to discard partial pages and restart from `byte_offset=0` (or re-link if the registration expired).
  - Submitted feedback reads inspect only the retained review document without requiring `harnx_plans`, so submitted quotes remain readable during review retention even if the plan is deleted.
  - Delivery fallback notices for both plan and diff reviews now point agents to `reviews_feedback` (or `bash_review_comments`) with immutable target, `generation`, and `revision` arguments—never telling agents to open browser review URLs (while preserving review URLs for human sharing).
- **Verification**:
  - Rust workspace build, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask quality --base f3414d189` (0 added findings), `scripts/check_changesets.py`, `git diff --check`, `cargo xtask test --base f3414d189` (8,988 passed, 8 skipped across 18 affected packages), 20-iteration Rust stress suites, Python client tests (32 passed) and CLI/YAML route tests (7 passed, 3 capability skips), and `review-web` (`tsc -b`, `oxlint`, 142 Vitest tests, production build, 2 Playwright E2E specs) all passed on the approved code head; Mnemosyne documentation updates passed `check_changesets.py` and `git diff --check`.
  - Follow-up non-blocking items logged from final review: narrow pending-create replay race in `PlanWorkspace.tsx`, skipping hosted TLS options on local plan reads in `harnx-review-client.py`, mapping raw Axum path/query rejections to JSON `Error::invalid` in `machine.rs`, and explicit `Plan` `retrieval_notice` arg assertions in `delivery/plan.rs`.
