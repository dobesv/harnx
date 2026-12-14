# review-web: 429 during comment create/reply must not post twice

## Goal
Fix https://github.com/dobesv/harnx/issues/3458: in review-web, a 429 response arriving while a comment create/reply is in flight aborts that request; server may already have committed it, user retries, duplicate comment.

## Expected
429 cooldown must not abort an in-flight non-idempotent write. Either let the write finish, or add idempotency key for creates/replies so the server drops repeats (or both). Add test: 429 lands between sending create and receiving response; retry must not create a second comment.

## Where
- `review-web/src/App.tsx` (create/reply paths, read-mode 429 handling cancelling in-flight work)
- `review-web/src/__tests__/reviewAppRateLimit.spec.tsx`
- Server side for review service (`crates/harnx-review`)

## Tasks
No tracked tasks.

## Decisions and learnings

### Repository conventions
- Rust workspace, Tokio async I/O, NATS connects frontends, workers, and tool servers. Toolchain pinned in `rust-toolchain.toml`, shared dependencies in `Cargo.toml`.
- Call `Value::sort_all_objects()` before hashing JSON (`serde_json/preserve_order`), add changesets for user-visible behavior changes, and use Conventional Commits.
- Verification pipeline (`docs/development/verification.md`): `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test`, `cargo xtask quality`, `python3 scripts/check_changesets.py`.
- Frontend (`review-web/AGENTS.md`): run from `review-web/` (`pnpm exec tsc -b`, `pnpm exec oxlint`, `pnpm exec vitest run`, `pnpm build`, `umask 0002 && pnpm test:e2e`).

### Root cause and architecture findings
- **Client (`review-web/src/App.tsx`, `review-web/src/lib/api.ts`)**: `applyRateLimitCooldown(error, 'read')` previously called `bumpContextEpoch()`, aborting `epochControllerRef` and all in-flight writes using `epochSignal`, while `scopedDrafts` stayed intact. When the user retried after cooldown, the same comment or reply was submitted a second time.
- **Backend (`crates/harnx-review`)**: Comments and replies are stored in NATS JetStream KV bucket `harnx_review_documents` (`512 KiB` max record). `harnx-review` runs multiple replicas, so idempotency records must live in `ReviewDoc` inside the same NATS CAS mutation (`ReviewStore::mutate`) rather than process-local memory or a separate KV bucket.
- **Transport**: Using the optional `Idempotency-Key` HTTP header avoids breaking `#[serde(deny_unknown_fields)]` on `CreateComment` and `AddReply` or existing machine callers. Keys are scoped to actor + operation (+ comment ID for replies) with a request digest.

### Implementation summary
1. **Split write epoch and idempotency keys**:
   - Client: `bumpReadEpoch()` fences reads and idempotent/version-guarded mutations; `bumpContextEpoch()` also aborts `writeControllerRef` and increments `writeEpochRef` on route changes, auth loss, CSRF rejection, actor switch, and logout. Create and reply use the write signal, drop drafts when the write epoch is current, and apply returned review state only if the read context still matches. `idempotencyKeysRef` stores a stable key per draft, reused on retry and dropped on success or `422 idempotency_key_reused`.
   - Server: `crates/harnx-review/src/reviews/idempotency.rs` accepts `Idempotency-Key` on browser create/reply and machine reply. Records live in `ReviewDoc.idempotency` (capped at 128 FIFO per doc, stripped from responses). Repeats return the current review without writing; mismatched payloads return `422 idempotency_key_reused`.
2. **Cooldown consistency and review fixes**:
   - `rateLimitSeqRef` increments whenever a cooldown starts; `clearRateLimitCooldownSince(seq)` and `settleCooldownAfterReload(seq)` prevent stale requests from clearing newer cooldowns or hiding the Retry card.
   - `rateLimitModeRef` keeps `'read'` mode and the later deadline when a write 429 arrives during a read cooldown.
   - `writeBusyTokenRef` ensures create and reply busy flags are cleared only by the request that set them, in `finally`.
   - Reply `409` and create/reply `422 idempotency_key_reused` trigger `refetchShownReview(target, actorId)` when still on screen.
   - Browser create checks replay before `service.file()`; idempotency records store only key and request fingerprint; machine reply replay after unsubmit is documented in `crates/harnx-review/docs/state-api.md`.
3. **Cooldown release reload, guarded clears, and doc accuracy**:
   - `cooldownReleaseNonce` triggers the file-batch effect when a blocking cooldown expires or is cleared, while skipping files that already have `fileErrors` so file 429s still require per-file Retry.
   - Edit, delete, complete, submit, viewed, and `refetchReviewAndViewed` use `clearRateLimitCooldownSince(seq)` (only auth/session/navigation paths clear unconditionally).
   - Updated `state-api.md`, `browser.rs`, `idempotency.rs`, and `docs/development/web.md` so create replay claims match `browser_gate` order and document that only reply cancel drops a key.
4. **PR #3482 CI, bot feedback, and unsettled key fixes (`954e9020a`, `eea8b5f51`)**:
   - Cooldown expiry timer only ends the cooldown when its scheduled deadline is still current, preventing a firing timer from clearing a newer, longer 429.
   - Create replay selects only a comment matching the draft rather than an unrelated newer comment.
   - Writes whose outcome is unknown (abort, network error, 5xx) retain their key and text in `unsettledKeysRef` after draft cancellation so retyping the same text replays the same key. A 4xx on retry (such as 429) does not drop an earlier attempt's unsettled key, success or 422 clears only matching keys, and a write sent before `clearAllDrafts` cannot record the previous actor's text afterward.
   - `idempotency::fit` evicts the oldest records before the 512 KiB record limit with 4 KiB headroom for NATS CAS headers, called from `ReviewStore::mutate`.
   - Bundled create/reply arguments into `NewComment` (crate-private) and `ReplyWrite`, extracted `comment_anchor`, added `model::test_support::doc()` and `ReviewFixture::review_document()`, clearing all 12 `rustqual` findings (`cargo xtask quality`: 0 added). Note: `// qual:test_helper` inside `#[cfg(test)]` is flagged as a stale suppression by `rustqual`.
