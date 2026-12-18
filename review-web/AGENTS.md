# Standalone review UI guidance

Run frontend commands from `review-web/`, never the repo root.
Use [the standalone review UI verification and invariants](../docs/development/web.md#standalone-review-ui-review-web):
`pnpm exec tsc -b` (never `tsc --noEmit`), `pnpm exec oxlint`, `pnpm exec vitest run`,
`pnpm build`, and `umask 0002 && pnpm test:e2e`. The `umask 0002` only mirrors hosts with
user-private groups; harnx-review enforces no cache permissions, and its startup under that
umask is covered by `crates/harnx-review/tests/it/permissive_paths.rs`, not by e2e.

- Backend HTTP, OAuth/CSRF, 429 throttle, and NATS review contracts:
  [harnx-review](../crates/harnx-review/README.md), [review state API](../crates/harnx-review/docs/state-api.md).
- Frontend verification, `RequestScope` CSRF binding, fences, and cooldowns:
  [Web and HTTP contracts](../docs/development/web.md#standalone-review-ui-review-web).

Packaged E2E (`pnpm test:e2e`) requires `pnpm build` first, Playwright Chromium, `git-http-backend`,
`PROTOC=/usr/bin/protoc` on `noexec` mounts, and pinned `nats-server` 2.15.3 on `PATH` (via `asdf`).
Keep `ReviewApiClient.getSession()` side-effect-free, require `RequestScope { csrfToken }` on every
non-GET write captured from the accepted session at action time, fence async updates with
`contextEpochRef` / `authCheckSeqRef` / `preservedActorId`, scrub drafts on true denial
(`403` except `csrf_rejected`, `404 ref_unavailable`), account switch, and logout, and never
auto-replay mutations or overflow 32-bit `setTimeout` slices on `429` cooldowns.
For plan reviews: keep `parseCompareRoute` from stealing `/plans/<repo>/compare/...`, never
mount `<img>` in `PlanMarkdown` (SPA navigation from commit pages skips `PLAN_PAGE_CSP`), resolve
`#fragment` links against `window.location.href` (`<base href>`), keep `planLoadSeqRef` owning
`planLoading` with its isolated `[]`-deps unmount bump, clear read-epoch busy flags via
`readBusyTokenRef`, keep `stale_comments` detached rather than re-anchoring inline, retain
`planPayload` in `unsettledKeysRef` so create retries replay the original revision/key, pin
`generation` on `SubmitConflictState`, and key attachment previews on `refreshNonce`.
