# harnx-mcp-remote: keep running and retry when NATS or the upstream is unavailable at startup

## Summary
- **PR 1 (merged as #3712):** Stop `harnx-mcp-remote` (shared NATS mode) crash-looping in k8s by retrying startup NATS connect and upstream catalog load with capped backoff (1s–60s), registering once both succeed.
- **PR 2 (merged as #3717):** In `--mcp-stdio` mode, evict and reconnect a dead upstream connection instead of caching it until proxy restart, without replaying the failing request, with a 10s reconnect deadline and URL/credential redaction on connect errors.
- **Follow-up (this branch):** Small test-and-docs follow-up from #3717's post-merge review (not a plan task). Accept `timed out` in the NATS startup test and move the Windows timing note in `docs/development/testing.md` to the bound-socket paragraph.

## Issue
https://github.com/dobesv/harnx/issues/3704 (closed by PR 1; PR 2 and this follow-up reference it)

## Tasks

### PR 1: Retry shared-mode NATS connect and upstream startup with backoff instead of exiting
- [x] **T1: Shared-mode startup retry loop, with tests and docs** (`completed`, merged as #3712 / `077f408f2`)
  - Implemented R1–R8 per D1–D9; acceptance A1–A8.
  - Shared-mode retries NATS connect and upstream catalog load with capped exponential backoff (1s–60s), biased shutdown cancellation, allowlisted NATS warning kinds, redacted upstream warnings, fresh session install only after `tools/list` succeeds, and fail-fast preflight checks.
  - `/healthz` stays 503 during retries; under `harnx worker`, the 15s `TOOL_STARTUP_TIMEOUT` still applies.

### PR 2: Drop a dead upstream connection in `--mcp-stdio` mode
- [x] **T2: Evict and reconnect a dead stdio-mode upstream connection** (`completed`, merged as #3717)
  - Evicts dead cached stdio upstream sessions (`Arc::ptr_eq` + `Arc<UpstreamSession>` leases), enforces `reinit_on_expired_session = false` across transports, uses strict `proxy_session_lost` matching, adds a 10s `RECONNECT_TIMEOUT` (first connect unbounded; expired queued reconnects skip handshakes), strips reqwest's URL and redacts URL/bearer/header secrets in connect errors, and counts connect failures in `harnx_tool_calls_total`.
  - Follow-ups filed outside this plan: #3718 (URL query secrets in stdio request errors), #1391 (15s tool-server registration limit).

## Decisions and learnings

### PR 1 decisions and status
- **D1–D9.** Option A (retry and register after catalog load), retry all network-phase errors including auth/TLS, keep `STARTUP_BUDGET` (10s) per attempt, create shutdown token before NATS connect with biased `select!`, hard-coded backoff constants, warn/info logging, fresh session installed only after `tools/list` succeeds, outer NATS retry loop with allowlisted kind formatter.
- Merged 2026-12-24 as #3712 (`077f408f2`). Note: macOS CI job on PR 1 never got a runner (GitHub capacity).
- Follow-ups noted from PR 1: stale doc comment on `ToolServerSupervisor::unregistered` in `harnx-runtime` and bind-and-drop port pattern in `crates/harnx-nats-common/tests/it/lazy_connection.rs`.

### PR 2 decisions, learnings, and status
- `src/server/upstream_session.rs` holds the stdio connection; `CurrentSession::forget` removes a session only if still current (`Arc::ptr_eq`) and logs once.
- `reinit_on_expired_session = false` applies to every transport via `transport::no_replay_config`.
- `session_loss::proxy_session_lost` accepts only transport close or rmcp's exact `"Session expired (HTTP 404)"` internal error.
- `src/server/connect.rs`: 10s `RECONNECT_TIMEOUT` started before the connecting lock; expired queued reconnects still use a live session but skip starting a handshake. First connect has no deadline.
- `src/server/connect_errors.rs`: `without_url()` removes reqwest's URL while keeping the cause chain; bearer, `--header`, and URL secrets (userinfo, query, Basic values) are redacted in one longest-match pass (`SAFE_UPSTREAM_FAILURE` fallback).
- `rustqual`: type names match across the workspace; `srp_module` stops counting production lines at the first trimmed line starting with `#[cfg(test)]`; `// qual:allow(coupling, deh)` must sit directly above the downcast.
- Merged 2026-12-25 as #3717 (including a test-only fix for macOS CI). Post-merge review approved with two optional follow-ups addressed in this branch:
  - In `crates/harnx-mcp-remote/tests/it/shared_nats/startup_retry.rs`, accept `timed out` alongside `IO error` and `recovery deadline exceeded` (no failure was observed; review found it).
  - In `docs/development/testing.md`, move the ~2s Windows CI timing note to the bound, non-listening socket paragraph.

### macOS bound-socket behavior
- On macOS (XNU), SYN packets to a bound, non-listening socket (`TCPS_CLOSED`) are dropped without a RST, so connects hang until timeout (~8s in CI on macos-26). Windows CI took ~2s for the same tests.
- When a test needs prompt failure: use `127.0.0.1:0` when any address works (`EADDRNOTAVAIL`/`WSAEADDRNOTAVAIL`/refused), or keep an accepted connection open for a server's previous address (`listener_with_held_port`, tested on Unix only; Windows untested).
- `nats_absent_at_startup_is_retried_until_it_registers` still holds a bound socket; its 2s connect attempts can time out before the 15s recovery window expires, so accepting `timed out` avoids a potential macOS flake.

### Verification (follow-up branch)
- `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test` (345/345, affected package), and `cargo xtask quality` (0 added findings) all pass.
