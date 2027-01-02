# Web and HTTP frontend contracts

[Documentation](../README.md) · [Contributor guide](README.md)

Verify the Web UI and preserve live state, modal, and tool-update behavior.

### Web/Frontend Verification

**Run frontend commands from the target package directory (`web/` or `review-web/`), never the repo root.** The root has no
`package.json`, so corepack cannot resolve the pnpm version and attempts to download
into a read-only cache, failing with `EROFS: read-only file system`. Both `web/package.json`
and `review-web/package.json` pin their pnpm version in `packageManager`.

For the main session UI (`web/`):

```sh
cd web
pnpm exec tsc -b                                    # Typecheck (NOT tsc --noEmit — root tsconfig has files: [] so it always exits 0)
pnpm exec oxlint                                    # Lint
pnpm exec vitest run                                # Unit tests
pnpm test:e2e                                       # Playwright end-to-end tests (Vite on port 5180)
```

**Use `tsc -b`, not `tsc --noEmit`.** Both `web/tsconfig.json` and `review-web/tsconfig.json`
set `files: []`, so `--noEmit` is hollow and always exits 0; `-b` builds the actual project references.

For the R5 runtime-note performance and production contrast suite (`web/tests/e2e/perf-runtime-notes.spec.ts`),
follow the full baseline-worktree build, baseline capture, and candidate `pnpm build` procedure in
[Runtime-Note Performance & Production Contrast (R5)](../../web/tests/README.md#runtime-note-performance--production-contrast-r5) —
running `playwright.perf.config.ts` standalone does not run `pnpm build` and fails candidate validation without a verified baseline `summary.json`.

### Standalone review UI (`review-web/`)

The standalone diff-review UI pairs with `harnx-review`; see [harnx-review](../../crates/harnx-review/README.md#browser-protocol-and-security) and [review state API](../../crates/harnx-review/docs/state-api.md) for the backend HTTP, OAuth/CSRF, 429 throttle, and NATS state contracts.

```sh
cd review-web
pnpm exec tsc -b                                    # Typecheck project references
pnpm exec oxlint                                    # Lint
pnpm exec vitest run                                # Unit/component tests (setup.ts fails on console.error/window.error/unhandledrejection)
pnpm build                                          # Production bundle into dist/ (required before packaged E2E)
umask 0002 && pnpm test:e2e                         # Packaged Playwright E2E against harnx-review
```

Plan review E2E (`review-web/tests/e2e/plan.spec.ts`) runs against `crates/harnx-review/tests/local_plan_fixture.rs`, a local-mode fixture that seeds a plan, tasks, notes and attachments in an isolated NATS server; `fixture_cli::shutdown_signal()` handles `SIGTERM` as well as `ctrl_c()` because `startCargoFixture` (`review-web/tests/e2e/fixture.ts`) stops spawned fixtures with `SIGTERM`. Plan pages differ from commit reviews in their client contract: the route is `/plans/<plan URL encoded once with encodeURIComponent>` and is decoded exactly once (the agent segment's `%2F` stays `%252F` in the path), there's no viewed state and no `/events` stream, so the page reloads after each mutation and offers an explicit Refresh. The link's `?token=` capability stays in the route; the client sends it as `X-Review-Token` on every `/api/plans/...` call, and it's part of the workspace key, so a different token resets the view. Attachments live on a separate origin: the client uses the server's `href` for each attachment and never builds an attachment URL itself, image previews are `<img>` elements linked to the same `href` and nothing is framed. The hosted (OAuth) flow is covered by the `hosted plan review` scenario in `packaged.spec.ts`: sign-in round trip on the tokenized link, attachments from a `127.0.0.2` attachment origin proxied by `packaged_smoke_fixture.rs`, the HTML mockup's sandbox, and Submit delivery. The backend contract is in [state-api.md](../../crates/harnx-review/docs/state-api.md#plan-reviews).

Packaged E2E (`review-web/tests/e2e/packaged.spec.ts`) builds and spawns `crates/harnx-review/tests/packaged_smoke_fixture.rs` against `review-web/dist`. Prerequisites: `pnpm build` already run, Playwright Chromium installed, `git` with `git-http-backend`, `PROTOC=/usr/bin/protoc` when Cargo's registry sits on a `noexec` mount (the spec defaults `PROTOC` to `/usr/bin/protoc` if unset), and pinned `nats-server` 2.15.3 on `PATH` (`.tool-versions`; e.g., `export PATH="$(asdf where nats-server)/bin:$PATH"`). Running under `umask 0002` makes the fixture's directories group-writable, as on hosts with user-private groups; harnx-review's startup under `umask 0002` is covered by `crates/harnx-review/tests/it/permissive_paths.rs`, not by this e2e.

`stickyFileHeader.spec.ts` and `longLines.spec.ts` in `review-web/tests/e2e/` answer the API in the browser with `openMockReview()` (`mockReview.ts`), so they need only `pnpm build` and Playwright Chromium: `pnpm exec playwright test stickyFileHeader longLines`. Use the same approach for scroll and layout checks, which jsdom can't make.

The diff library scrolls long lines in `[data-code]` panes inside its shadow root. `DiffScroller` (`review-web/src/lib/diffScroller.ts`) hides those panes' scroll bars and links the pane with the longest lines to `.rv-diff-scrollbar`, which sticks to the bottom of the viewport. Don't give an ancestor of the bar an `overflow` that makes it a scroll container (`clip` is fine), or it stops sticking.

Preserve these client invariants in `review-web/`:

1. **Session-bound CSRF (`RequestScope`)** — `ReviewApiClient` (`review-web/src/lib/api.ts`) stores no shared/mutable `csrfToken`, and `getSession()` has no side effects. Every non-GET method (`logout`, `openReview`, `reopenSnapshot`, `getFile`, comment/reply/completion/submit mutations, `putViewed`) requires `RequestScope { csrfToken, signal }` captured from the accepted session (`sessionRef.current` / `activeSession`) at action time. A discarded `getSession()` response (closed SSE, stale `contextEpochRef` or `authCheckSeqRef`, or actor switch) must never swap the token sent by later writes; mutating shared client state there once allowed account A's retained draft to submit with account B's credentials. Logout is the one write that retries itself: on `csrf_rejected`, `revokeSession()` (`review-web/src/App.tsx`) refreshes the session and retries once with the new token, but only for the same `github_user_id`. If the account changed, it reports `session_changed` and waits for an explicit retry.
2. **Actor and epoch fences** — `contextEpochRef` + `AbortController` (`bumpReadEpoch()` / `isCurrentEpoch()`) and `authCheckSeqRef` (`review-web/src/App.tsx`) fence compare/file/review/viewed/SSE and session-check responses. A read `429` and the Retry reload (`loadComparison`) bump only the read epoch. Route changes, auth loss, `csrf_rejected`, actor switch and logout call `bumpContextEpoch()`, which also aborts the separate write fence (`writeEpochRef`/`writeControllerRef`, checked with `isCurrentWriteEpoch()`) used by comment create and reply, so a cooldown never cancels a write the server may already have applied. A write that outlives a read epoch updates the view only if the same review target and generation are on screen, and its follow-up refetch (`refetchShownReview()`) uses the current read epoch. Its busy flag is cleared only by that request settling (`writeBusyTokenRef`), so the draft can't be cancelled and resent while it's in flight. Create and reply send an `Idempotency-Key` that stays the same for retries of one draft (`idempotencyKeysRef`) and is dropped once the draft saves, on `422 idempotency_key_reused` (which also refetches the review), or when a reply draft is cancelled, so a retry can't post a duplicate. A write whose outcome the client never saw (aborted, network failure, 5xx) leaves its key and text in `unsettledKeysRef` (up to 8 texts per draft; a 422 doesn't clear them), so a cancelled and reopened draft with the same text replays that key. This replay is best effort: the server keeps only the newest 128 keys per review, so a retry after many other keyed writes can post a duplicate. The cooldown expiry timer only ends the cooldown whose deadline it was scheduled for, so a stale timer can't clear a newer, longer one. A review refetch requested during a cooldown (after a `409` or `422`) waits in `pendingShownRefetchRef` and runs when the cooldown ends. Closing a create composer keeps both the draft and its key. `scopedDraftsRef` and `scopedEditBaselinesRef` mirror React state synchronously so post-`await` save handlers preserve newer keystrokes and advance edit baselines to the server-acknowledged `content_version`.
3. **Draft scrubbing vs. hidden retention** — `clearAllDrafts()` scrubs drafts on logout, actor switch (`github_user_id` change or unverifiable prior actor), and true denial (`403` other than `csrf_rejected`, or `404 ref_unavailable`). Across `401`, `403 csrf_rejected` verification, `429 github_rate_limited`, and transient `5xx`/network `getSession()` errors, drafts remain hidden behind `preservedActorId` and restore only after `getSession()` confirms the same `github_user_id`. A `401` doesn't always mean the browser session ended: harnx-review also answers `401 authentication_required` when GitHub rejects its own credential twice. In local mode, which has no sign-in, the token card then shows the server's message.
4. **Rate-limit cooldowns** — `scheduleCooldownExpiry` (`review-web/src/lib/rateLimit.ts`) chains `setTimeout` slices bounded by `MAX_TIMER_SLICE_MS` (`2_147_483_647`) so large `retry_after_seconds` values never overflow 32-bit timers without shortening the wait. Active cooldowns (`isRateLimitCooldownActive()`) pause SSE, abort parallel file fetches on `file` `429`, guard network handlers without auto-replaying mutations, and clear on `401`, true denial, logout, or actor switch. Each cooldown bumps `rateLimitSeqRef`; a review, file, viewed or comment request that succeeds clears the cooldown only if none started while it was in flight (`clearRateLimitCooldownSince()`, or `settleCooldownAfterReload()` for `loadComparison`), since the expiry timer resets `rateLimitUntilRef` to 0 and a deadline comparison can't tell. Session, logout and actor-switch paths clear it unconditionally. When a cooldown ends (expiry or clear), `cooldownReleaseNonce` triggers `syncEligibleVisible()` on the file-fetch scheduler so visible unfailed files skipped during cooldown load; files that already failed wait for their own Retry. A write `429` that lands while the read-`429` card is up keeps mode `read` (the card is the only way back to the cleared payloads) and the later of the two deadlines.
5. **Lazy file fetching, `503 preparing` retries, and single-GET reconcile** — `FileFetchScheduler` (`review-web/src/lib/fileScheduler.ts`) bounds `POST /api/file` concurrency to 4 in flight and 1 queued/in-flight entry per file key, fed by one `IntersectionObserver` across `FileDiffCard` sections (`FILE_PREFETCH_ROOT_MARGIN = '400px 0px'`). Each `getFile` request also carries a `FILE_FETCH_TIMEOUT_MS` (60s) abort timeout so stalled requests free slots and surface a retryable error. On `503 preparing`, `retryWhenReady` (`review-web/src/lib/api.ts`) retries `compareWhenReady`, `reopenSnapshotWhenReady`, and `openReviewWhenReady` within a shared `PREPARING_MAX_WAIT_MS` (35m, exceeding the server's 30m clone/fetch limit) aborted by read-epoch changes, while `FileFetchScheduler` deletes the file from `inFlight` and calls `drain()` before sleeping in `preparingWait` / `preparingHistory` (cleared on `resetBatch()` and `abortForCooldown()`) so preparing files don't pin concurrency slots; comment mutations never auto-replay `preparing`. Visibility-driven fetches wait until initial `getViewed` settles (`viewedSettledRef`, mirrored in `viewedSettled` state) so viewed-collapsed cards are not fetched prematurely; until then each unloaded card shows "Waiting for viewed state before loading." and a **Load diff** button that goes through the priority queue, so a stalled viewed read never strands the page. Expanding a collapsed file, clicking Retry, or selecting an uncollapsed unloaded file in `FileTree` (`onSelectFile`) jumps the priority queue; queued cards that leave the viewport before dispatch are dropped until visible again. `bumpReadEpoch()` and `bumpContextEpoch()` call `detachSnapshot()` synchronously so pre-commit visibility or priority events cannot fetch the old snapshot, and `file` `429` calls `abortForCooldown()`, which aborts sibling in-flight file reads and drops queued visibility work but keeps queued priority requests (Retry, Load diff, expand, tree jump) so they dispatch first when the cooldown ends. `refetchReviewAndViewed` (`review-web/src/App.tsx`) issues one `GET .../viewed` when the response carries the additive `review` field, falling back to `GET /reviews/...` when `review` is absent and running generation discovery on `410 review_expired`. Any other `getViewed` failure except `429`, `401`, `403` and `404 ref_unavailable` (`endsReadWithoutFallback()`) still reads the review: if its generation changed, the successor's viewed state is read and applied; if not, the original failure is reported. Those four end the pass without another request.

6. **Plan review workspace (`PlanWorkspace`, `PlanMarkdown`, `routes.ts`)** — `parseCompareRoute` (`review-web/src/lib/routes.ts`) matches `/plans/<encoded>` only when `!(parts.length >= 4 && parts[2] === 'compare')` so compare URLs for a GitHub owner named `plans` aren't stolen. `PlanMarkdown` (`review-web/src/components/PlanMarkdown.tsx`) wraps `SafeMarkdown`, which never mounts `<img>` (and uses `InsideLinkContext` to avoid nested `<a>` tags for linked images) because SPA navigation from a commit page doesn't reload the HTML shell with the server's `img-src 'self' data: blob:` CSP, caps document-wide GFM table padding at `2_000` missing cells across rendered flow and reachable footnotes before `remark-rehype` runs (swapping over-budget tables — and surplus-cell tables in comment mode — for source `<pre><code>` before scanning refs inside them, skipping plan-mode cells at index `>= align.length` that `mdast-util-to-hast` discards so invisible footnote refs can't spend the budget, while genuine unpadded tables still render as tables), guards against pathological Markdown by rejecting very long delimiter runs (`hasLongDelimiterRun`: >500 consecutive `*`/`_`/`~` outside pure separator lines) before parsing, then measuring real mdast depth iteratively right after `remarkGfm` (`remarkGuardDepth`, `MAX_MDAST_DEPTH = 100`, swapping deeper trees directly to `.rv-markdown-plain-fallback` without throwing so React logs no error and before recursive transforms, `remark-rehype`, or Blink see them). Only consecutive delimiter runs are bounded before parsing: thousands of separate openers (for example, 2,000+ `![`) can still stall parsing for a few seconds at 16 KiB, and longer in larger plan text. A comment-sized text recovers after that; we chose not to add source heuristics because they misjudge normal text. Plan fallback shows source after the BOM and front matter are stripped. `<ReactMarkdown>` is also wrapped in `MarkdownErrorBoundary` (resetting when `body` or `commentMode` changes) so unexpected parse/render failures fall back to only that item's raw text in `.rv-markdown-plain-fallback` (`white-space: pre-wrap; overflow-wrap: anywhere`) without blanking the page or crashing the renderer, and a single leading U+FEFF BOM is stripped before parsing so source slices stay aligned. `SafeMarkdown` also passes `footnoteLabelProperties: { className: ['rv-sr-only'] }` so the GFM Footnotes heading stays screen-reader-only, passes module-level `ScrollablePre` and `MarkdownTable` components (avoiding remounts on CID prop changes during plan refresh) that make overflowing `pre` and table wrappers keyboard-focusable (`tabIndex={0}`, `role="region"`, `aria-label`) via `ResizeObserver` and `MutationObserver`, uses `.rv-ol-wide` (`padding-left: calc(var(--rv-ol-digits) * 1ch + 0.9em)`) only on ordered lists whose largest rendered number has 3+ digits (from `start` + item count or explicit item values, including nested lists; GFM's generated footnote list isn't widened at 100+ footnotes) so ordinary lists keep outside markers and the default `1.5em` hanging indent while long markers never clip, strips `react-markdown`'s `node` prop in `MarkdownOl`, `ScrollablePre`, `MarkdownTable`, heading, and link renderers so it never leaks to the DOM, resolves `#fragment` links against `window.location.href` (`resolveFragmentHref`) so `<base href>` doesn't send in-document anchors to the app root, renders blocked/empty link targets as non-interactive `<span>` elements instead of `<a href="">`, and renders `cid:` links as inert `<span>` references when neither an eligible `htmlAttachmentUrls` entry nor a matching `onSelectCidUrl` target is available (`CidLinkProps` requires `knownCidUrls` whenever `onSelectCidUrl` is passed). `CommentMarkdown` (memoized with `React.memo`, alongside `PlanMarkdown`) shares `SafeMarkdown` for comments, replies, and future submission messages: it does not strip leading YAML front matter (so a leading `---` renders as a horizontal rule rather than disappearing), turns single line breaks into `<br>` elements, shifts `#`–`######` headings down to `h3`–`h6` with matching compact sizes, wraps escaped raw HTML/JSX nodes in `pre-wrap` spans/divs using `data.hChildren` (block HTML/JSX preserves indentation; inline split-tag continuation indentation is stripped by `mdast-util-from-markdown` before plugins run), and preserves otherwise-dropped GFM text (tables with surplus body cells, unused/duplicate link and footnote definitions, code fence info-line meta, and non-sequential ordered list numbers), hoisting active first bindings out of unused or duplicate footnotes so links never change destination and used footnotes never lose their target; `PlanMarkdown` keeps `stripFrontMatter` enabled and standard CommonMark line breaks and heading levels. In `PlanWorkspace` (`review-web/src/components/PlanWorkspace.tsx`), `planLoadSeqRef` (not `isCurrentEpoch`) owns `planLoading`/`onPlanLoadingChange` so a `429` in an overlapping `loadPlan()` calling `bumpReadEpoch()` cannot strand a newer `reloadPlanAfterMutation()` in loading state, and `planLoadSeqRef.current += 1` runs in an isolated `[]`-dependency unmount `useEffect` because plan-to-plan navigation remounts by `key` without `bumpContextEpoch()` while callback prop identity changes must not invalidate in-flight loads. Read-epoch mutation busy flags (`edit`, `delete`, `complete`, `submit`) use per-request tokens (`readBusyTokenRef`) cleared in `finally` and reset in `loadPlan()`, comments in `stale_comments` always stay detached in `.rv-file-annotations` with their stored quote instead of re-anchoring inline on updated item lines, unsettled create attempts store `planPayloads` (a newest-first deduplicated list of uncertain `(generation, body, item_url, revision, lines)` payloads) and `planPhase` (`'retry_original' | 'rebase' | 'reconcile_original'`) in `unsettledKeys`/`unsettledKeysRef` so each uncertain create or same-key rebase is prepended via `prependPlanPayload` and replayed newest-first with its `Idempotency-Key`, `409` transitions to explicit `'rebase'` while preserving all uncertain candidates, `422 idempotency_key_reused` on an explicit rebase transitions to `'reconcile_original'` with all preserved candidates so the user can acknowledge the late-committed save without duplication, and a `422` while replaying `planPayloads[0]` shifts off that candidate and steps to the next earlier candidate in `'reconcile_original'` (clearing pinned payloads only when none remain so retries cannot loop, with out-of-range line composers offering `Check rev N save` while an earlier candidate remains), `explicitSelectionTouchedRef` tracks per-generation explicit selection changes so delayed fresh creates revealed by manual `Refresh` auto-select unless explicitly deselected while replays preserve deselection, `SubmitConflictState` pins `generation` alongside `refreshedRevision` in both `App.tsx` and `PlanWorkspace.tsx` (and when a newer forward read invalidates an active conflict, clears the stale `Confirm` action while keeping a visible `submitError` rejection notice via `formatStaleSubmitConflictNotice` until resubmitted or scrubbed, while reverse-order reads are ignored), and image attachment `<img>` previews key on `refreshNonce` so Refresh reloads them and link to the full image in a new tab, as does the card's header; eligible HTML attachments mount no `<iframe>` and instead resolve via exact canonical `eligible && preview === 'html'` lookup to native `target="_blank" rel="noopener noreferrer"` links in the attachment card, `PlanSidebar` and `PlanMarkdown` (including image-style CID links outside outer anchors), while ineligible HTML keeps in-page card selection and refusal display.

### Session status vs the `/events` wake-up channel

The SSE `/events` endpoint (`session_routes.rs:173`) carries only lossy wake-ups
(`session-updated {after_seq}`, `read-updated`), NOT the authoritative run lifecycle.
Run status flows through the AG-UI run stream:

- **RUN_STARTED/RUN_FINISHED/RUN_ERROR**: emitted by the assistant-ui POST to
  `/v1/agents/{agent}/sessions/{session}` (`ag_ui.rs:1219`). The server derives
  `RUN_FINISHED` from durable completion (`TurnEnd` or `Cancel`); `RUN_ERROR`
  signals worker loss or task failure.
- **turn_interrupted / hitl_pending_approval**: reconstructed from the durable
  log and sent as AG-UI `CUSTOM` events during promptless attach (`ag_ui.rs:1640`).
- **notice**: a live `CUSTOM` event `{ level: 'warning' | 'error', message }` for
  `NoticeEvent::Warning` and `NoticeEvent::Error`. It isn't durable and never means
  that the run failed. `NoticeList` shows notices until the next prompt is sent.

The Web UI NO LONGER polls JSON-RPC `session/get` for status. Sub-agent rows
derive `running`/`done`/`failed`/`cancelled`/`awaiting_approval` from AG-UI events
on the child stream (`SubAgentSessionNotes.tsx:81`); foreground interruption uses
local optimistic state cleared by the run terminal. When status appears stale,
reload re-hydrates from the authoritative log.

Error banner clearing is tracked by origin in `web/src/errorBannerState.ts`
while `PendingContext` keeps the single `errorText` / `setErrorText` API:

- **Request/stream failure** (`HarnxHttpAgent.handleRunFailure`, e.g. HTTP 503):
  stream-driven clearing when a later request receives `RUN_STARTED`. While
  present it displays above unresolved run, history, compaction and UI-action
  errors; clearing it restores the highest-ranked unresolved error underneath.
- **Server run error** (`RUN_ERROR`): stream-driven clearing when a later run
  emits output (`TEXT_MESSAGE_START`, `TOOL_CALL_START`, `REASONING_START`,
  `REASONING_MESSAGE_START`, `THINKING_START`, or `THINKING_TEXT_MESSAGE_START`),
  never on an idle attach or snapshot.
- **History warning** (`session_history_warning`): kept in its own `history`
  origin so run output and idle attaches do not clear it. It ranks below every
  other error, because each attach replays all of a session's warnings and they
  would otherwise hide a `RUN_ERROR`. Only the latest warning is kept.
  Clears only on full reset (`setErrorText(null)` or session switch).
- **Compaction failure** (`session_compacting_failed`): stream-driven clearing
  when a later compaction starts or completes.
- **User-action error** (non-empty `setErrorText`): drops any active `request`
  error so the new action error displays immediately. Empty strings are ignored.
  `setErrorText(null)` and session switch clear every stored origin.

Limit: if a later run finishes before the client attaches, only a snapshot and
`RUN_FINISHED` arrive, so an earlier `run` error stays visible until another run
streams output or the user resets the banner. A `compaction` error likewise waits
for another compaction or a reset.

### `session/get` state is derived per read, never cached

`state` in `session/get` (`session_state_json` in `ag_ui_rpc.rs`) is a pure
derivation from one durable read — log entries plus the lease sample
(`load_nats_session_state` in `harnx-serve/src/lib.rs` → `derive_state_from_read`
in `session_actor.rs`). Every replica, and this actor after a failed follow,
derives the same answer, so the actor never assigns a terminal state itself:
`fail_run` (`session_actor.rs`) only closes the stream segment and broadcasts
`RUN_ERROR`, leaving `self.state` to the next read (regression test
`failed_follow_keeps_derived_state_and_broadcasts_run_error`). A read samples
the lease once and cannot poll, so stall detection (`stalled_turn.rs`) proves a
stall from what that single read has and reports `running` whenever it can't.
Prompt rows aren't reliably timestamped: an unclaimed prompt ages from its
admission record's `admitted_at` (`prompt_admission()`), and `worker_lost`
ages from the worker's last timestamped write, within
`harnx_runtime::nats_session::WORKER_LOST_GRACE` (the follower watchdog's
window — don't duplicate it). Wire shapes: [JSON-RPC control plane](../../crates/harnx-serve/docs/control-plane.md#2-json-rpc-20-control-plane)
(`session/get`); background: [busy-state reflection](../nats/clients.md#busy-state-reflection-for-remote-workers)
("stalled" paragraphs).

### Modal and overlay patterns in web

Archived history browse-back (`ArchivedHistoryViewer`) and other modal overlays follow these
invariants:

1. **Focus trap** — `useHistoryDialog` traps Tab/Shift+Tab within the dialog using
   `FOCUSABLE_SELECTOR` (`web/src/useHistoryDialog.ts`), including visible,
   non-hidden/non-inert native `details > summary:first-child` disclosures while
   excluding descendants of collapsed `<details>`, `hidden`/`inert` subtrees, and
   disabled controls. Focus moves to the close button on mount and restores the
   previously-focused element on unmount (ESC or close button).

2. **Background inert** — The opening effect sets `inert` and `aria-hidden="true"` on
   `.app-container` and `overflow: hidden` on `document.body`. The cleanup effect removes both
   attributes and restores the previous scroll state, even on unexpected unmount (session
   switch, provider unmount, navigation).

3. **Stale fetch guard** — `executeFetch` in `web/src/useHistoryPageLoader.ts` combines a generation counter (`activeRequestIdRef`) and
   `AbortController` to abort superseded requests. State updates check the current generation
   before applying. The abort signal is passed to `getSessionHistory`.

4. **Read-only transcript** — Archived history rendering uses the same markdown components as the
   main transcript (`MarkdownCode` with `SyntaxHighlighter`, accessible table wrapper) and the
   same shared literal native disclosure (`web/src/components/RuntimeNoteBlock.tsx`) for
   classified runtime notes in `history_runtime_notes`. No composer, execution actions, or
   context injection.

See `web/src/ArchivedHistoryViewer.tsx`, `web/src/ArchivedHistoryMessages.tsx`,
`web/src/components/RuntimeNoteBlock.tsx`, `web/src/runtimeNoteDisplay.ts`,
`web/src/useHistoryDialog.ts`, `web/src/useHistoryNavigation.ts`,
`web/src/useHistoryPageLoader.ts`, `web/src/__tests__/archivedHistory.spec.tsx`,
`web/src/__tests__/RuntimeNoteBlock.test.tsx`,
`web/src/__tests__/RuntimeNoteMountedFlow.test.tsx`,
`web/src/__tests__/RuntimeNoteProfiler.test.tsx`,
`web/tests/e2e/runtime-notes.spec.ts`, and
`web/tests/e2e/perf-runtime-notes.spec.ts` for implementation, isolation
profiling, compositor-correlated performance, and production contrast coverage.
Manual AT (`NVDA`+Chrome, `VoiceOver`+Safari), physical touch, `400%` zoom, and
OS `forced-colors` verification remain manual release gates outside Playwright
emulation.

Runtime-note transport negotiation and atomic snapshot ordering are defined in
[`harnx-serve` history docs](../../crates/harnx-serve/docs/history.md#runtime-note-display-companions).

Wire contract for `session/get` and live snapshots (AG-UI `MESSAGES_SNAPSHOT` /
CUSTOM `session_compaction`): the synthetic summary message is an AG-UI **assistant** role with
string `content`. External consumers (e.g. workflow-bot) read only `role` + string content and
ignore new fields. New metadata fields (`compaction.*`, optional) are additive; do not change
the shape of existing `history_snapshot` rows.

### Web `tool_update` SSE event and client reducer

The web client (`harnx-serve`) emits `tool_update` custom SSE events for `ToolEvent::Update`, carrying `{ tool_call_id, markdown?, status?, title?, kind?, locations?, usage? }`. Only present fields are included; omitted fields mean "no change".

The client-side reducer (`web/src/toolUpdates.ts`) applies patch semantics matching the Rust side:

- Omitted/undefined fields leave current state unchanged
- `locations: []` explicitly clears locations (empty array is meaningful)
- Terminal status (`Completed`, `Failed`) from live updates is ignored — UI status comes from the tool result, not from patches

The `ToolCallCard` component uses live fields when present: `title` overrides `toolName`, `markdown` takes precedence over `toolSummary`, `kind` maps to icons, and `locations` display as `file:line` pairs. Presentation logic (`web/src/toolCallPresentation.ts`) enforces precedence: error/action-required icons and border colors never get masked by live `kind` or `status`.

### Tool call coalescing side channel

Coalescing keys reach the Web client on two paths, both additive (existing
`history_snapshot` rows and `MESSAGES_SNAPSHOT` messages keep their `role` and
`content`):

- **Live:** `CUSTOM tool_summary` `{ tool_call_id, markdown?, coalesce_key? }`
  follows `TOOL_CALL_START` (`emit_optional_tool_summary` in
  `harnx-serve/src/ag_ui.rs`). It is sent for key-only calls too, so the reducer
  must not assume `markdown` is present.
- **Snapshots:** request the `tool-coalesce` token in
  `x-harnx-snapshot-features` (comma-separated alongside `history-reasoning` and
  `runtime-notes`). With `tool-coalesce`, every `MESSAGES_SNAPSHOT` includes
  `CUSTOM history_tool_coalesce`, whose `value` maps tool call IDs in that
  snapshot to keys and replaces the previous map wholesale, including `{}`.
  Without `runtime-notes`, with `history-reasoning, tool-coalesce` the order is
  `MESSAGES_SNAPSHOT`, `history_reasoning`, `history_tool_coalesce`; with
  `runtime-notes`, the explicit unit closes open lifecycles first if needed,
  then emits adjacent `history_snapshot_start` and `MESSAGES_SNAPSHOT`,
  `session_compaction` (including `null`), enabled `history_reasoning`, enabled
  `history_tool_coalesce`, and `history_runtime_notes` last (see
  [`harnx-serve` history docs](../../crates/harnx-serve/docs/history.md#runtime-note-display-companions)).
  JSON `session/get`, `session/history`, and `GET .../history` always include
  the same map as `history_tool_coalesce`.

Server side: `SnapshotFeatures` and `expand_live_event` in
`harnx-serve/src/transcript_snapshot.rs`, snapshot streaming in
`harnx-serve/src/snapshot_source/write.rs`, remote follow batching in
`harnx-serve/src/ag_ui_remote_follow/frames.rs`. Key semantics, snapshot/live
precedence and the grouping rule are in
[Tool call coalescing](../../crates/harnx-serve/docs/clients.md#tool-call-coalescing).

#### Web rendering of coalesced runs

The Web client folds runs at render time; transcript rows are never merged or
rewritten, so reloads and history paging fold the same way.

- `web/src/ChatProvider.tsx` sends `x-harnx-snapshot-features:
  history-reasoning, tool-coalesce, runtime-notes` on same-origin requests. In
  explicit `runtime-notes` units, `history_tool_coalesce` and its snapshot
  result IDs (`historyCoalesceResultIds`) are staged inside the unit and
  committed atomically with `MESSAGES_SNAPSHOT` on the final
  `history_runtime_notes` companion, exposing `historyCoalesceKeys` and
  `historyCoalesceResultIds` through `useAgUiDisplayExtras<HarnxDisplaySidecar>()`.
  `useThreadToolFold` (`web/src/ToolFoldContext.ts`) reads those sidecar fields
  when active and falls back to `UsageContext.coalesceKeys` (which also holds
  `live` keys from `tool_summary`) when the sidecar is absent on legacy paths.
  When `history_tool_coalesce` commits (explicit unit or legacy companion),
  `snapshotResultIds` becomes the precedence fence: a call whose result is in
  the latest snapshot uses only the history map, so an absent key there means
  unkeyed even if a live `tool_summary` sent one. Other calls use the live key,
  falling back to history. On legacy streams without `history_snapshot_start`,
  the companion is consumed like `history_reasoning`: it isn't forwarded and
  doesn't flush buffered messages. Keys reset on agent or session switch.
- `web/src/toolCoalescing.ts` holds the pure logic: `lookupCoalesceKey`,
  `foldRuns` (mirror of the Rust grouping rule; a repeated call ID is a
  boundary; as there, only an empty key means unkeyed and keys compare
  exactly, untrimmed) and `foldThreadToolCalls`, which walks the assistant-ui thread.
  Non-assistant messages and visible text break a run; reasoning and
  whitespace-only text are neutral.
- `ThreadMessages` (`App.tsx`) computes the fold once per thread with
  `useThreadToolFold` (`web/src/ToolFoldContext.ts`; it skips the walk when no
  call is keyed) and holds each run's expanded state, keyed by the run's first
  call ID so it survives the card moving to a new latest call.
  `web/src/FoldableToolCallCard.tsx` is the tool fallback: hidden members
  render nothing and the latest member renders `ToolCallCard` with a `×N` pill
  (`.aui-tool-call-count`, with visually hidden "N consecutive calls" text).
  Expanding it lists every member as its own collapsible card
  (`.aui-tool-call-group`), each with its call and result. `ChatMessage` drops
  a message whose parts are all hidden members or blank text; think-only text
  keeps the message, since on servers without history reasoning it is the
  only thinking display.
- Sub-agent rows: a hidden member's row moves into the expanded run. Live
  progress for one invocation reported under several waits moves its row to
  the latest wait and that wait's message (`applyProgress` in
  `web/src/subAgentNotes.ts`, ordered by `toolCallOrder`), even after the
  child is done, so a run's row stays on the visible card.
- Mock coverage: session `session-tool-coalesce` in
  `web/src/mocks/toolCoalesceFixtures.ts` (not in the session list, so other
  screenshots are unchanged), unit tests in `web/src/__tests__/toolCoalescing.test.ts`,
  `ToolCoalescingRender.test.tsx` and `ChatMessageFold.test.tsx` (the real
  `ThreadMessages` path on an external-store runtime), and `web/tests/e2e/tool-coalesce.spec.ts`.
