# harnx-mcp-remote: keep running and retry when NATS or the upstream is unavailable at startup

## Summary
- **PR 1 (merged as #3712):** Stop `harnx-mcp-remote` (shared NATS mode) crash-looping in k8s by retrying startup NATS connect and upstream catalog load with capped backoff (1s–60s), registering once both succeed.
- **PR 2 (this PR):** In `--mcp-stdio` mode, evict and reconnect a dead upstream connection instead of caching it until proxy restart, without replaying the failing request, with a 10s reconnect deadline and URL/credential redaction on connect errors.

## Issue
https://github.com/dobesv/harnx/issues/3704 (closed by PR 1; PR 2 references it)

## Tasks

### PR 1: Retry shared-mode NATS connect and upstream startup with backoff instead of exiting
- [x] **T1: Shared-mode startup retry loop, with tests and docs** (`completed`, merged as #3712 / `077f408f2`)
  - Implemented R1–R8 per D1–D9; acceptance A1–A8.
  - Shared-mode retries NATS connect and upstream catalog load with capped exponential backoff (1s–60s), biased shutdown cancellation, allowlisted NATS warning kinds, redacted upstream warnings, fresh session install only after `tools/list` succeeds, and fail-fast preflight checks.
  - `/healthz` stays 503 during retries; under `harnx worker`, the 15s `TOOL_STARTUP_TIMEOUT` still applies.

### PR 2: Drop a dead upstream connection in `--mcp-stdio` mode
- [x] **T2: Evict and reconnect a dead stdio-mode upstream connection** (`closed`)
  - Depends on: T1 merged.
  - Problem: `RemoteProxyServer::ensure_connected` cached the first successful `RunningService` and never dropped it, so after upstream restart, session expiry, or transport close, every later request failed until proxy restart.
  - Requirements:
    - **S1.** When the cached upstream connection is dead (transport closed, or a request fails with a session-lost error), drop it so the next request reconnects. Keep single-flight connecting.
    - **S2.** Never replay a request that may have executed upstream; the failing request returns its error once, and the next request reconnects. Keep `reinit_on_expired_session = false` semantics.
    - **S3.** Errors and logs keep existing redaction and avoid leaking URL, bearer, or header credentials.
    - **S4.** Log a session loss once per lost connection, not per request.
    - Out of scope: re-copying upstream capabilities/instructions into the already-answered downstream `initialize`; forwarding `tools/list_changed`.
  - Acceptance criteria:
    - **B1.** Upstream session expires (404 on next tool POST) → failing call returns an error without replay; next call succeeds on a new session (`initialize_count` increases).
    - **B2.** Upstream transport closes / upstream process restarts → next request reconnects and succeeds without restarting the proxy.
    - **B3.** Secrecy: configured bearer, header, and URL secrets never appear in connect errors or stderr across loss and reconnect.
    - **B4.** No regressions: existing `lazy_connect` and `src/server.rs` tests stay green.
  - Files: `.changeset/mcp-remote-stdio-reconnect.md`, `crates/harnx-mcp-remote/README.md`, `crates/harnx-mcp-remote/src/{lib.rs,native/upstream_auth.rs,server.rs,session_loss.rs,shared_nats/toolset.rs,transport.rs}`, `crates/harnx-mcp-remote/src/server/{connect.rs,connect_errors.rs,reconnect_tests.rs,upstream_errors.rs,upstream_session.rs}`, `crates/harnx-mcp-remote/tests/it/{client_credentials/fixture.rs,client_credentials/safety.rs,main.rs,shared_nats.rs,shared_nats/upstream.rs,stdio_reconnect.rs}`, `docs/development/{quality.md,tool-servers.md}`, `docs/tool-credentials.md`.

## Decisions and learnings

### PR 1 decisions and status
- **D1–D9.** Option A (retry and register after catalog load), retry all network-phase errors including auth/TLS, keep `STARTUP_BUDGET` (10s) per attempt, create shutdown token before NATS connect with biased `select!`, hard-coded backoff constants, warn/info logging, fresh session installed only after `tools/list` succeeds, outer NATS retry loop with allowlisted kind formatter.
- Merged 2026-12-24 as #3712 (`077f408f2`). Note: macOS CI job on PR 1 never got a runner (GitHub capacity).
- Follow-ups noted from PR 1: stale doc comment on `ToolServerSupervisor::unregistered` in `harnx-runtime` and bind-and-drop port pattern in `crates/harnx-nats-common/tests/it/lazy_connection.rs`.

### PR 2 scope decision
- After PR 1 delivery, user asked to add the `--mcp-stdio` dead-connection fix as PR 2 of this plan, starting from `main` after PR 1 merged.

### T2 implementation decisions
- `src/server/upstream_session.rs` holds the stdio connection. `CurrentSession::forget` removes a session only if it is still the current one (`Arc::ptr_eq`), so a late failure can't evict its replacement, and only the request that removes it logs.
- Each request holds an `Arc<UpstreamSession>`. Dropping rmcp's `RunningService` cancels every request on it, so a dropped session closes only after its other requests finish.
- `reinit_on_expired_session = false` now applies to every transport this crate builds (`transport::no_replay_config`). Previously rmcp re-initialized and re-sent the POST after a 404 in stdio mode; now the failing request returns its error and the next reconnects.
- `session_loss::proxy_session_lost` is stricter than shared-mode `session_lost`: it accepts only rmcp's exact `"Session expired (HTTP 404)"` internal error, so an upstream JSON-RPC error with similar text doesn't evict. Shared-mode matching is unchanged.
- Connection refused is not classified as a lost connection, matching shared mode.
- Error mapping moved unchanged from `src/server.rs` to `src/server/upstream_errors.rs` to stay under rustqual's 300-line module limit.

### T2 review fixes
- **Reconnect deadline (`src/server/connect.rs`):** `RECONNECT_TIMEOUT` is 10s, matching shared mode. It starts when a request arrives, before the connecting lock, so queued requests fail together instead of timing out serially. It covers `--client-id` mode too, token exchange included. The first connection still has no deadline (`CurrentSession::is_reconnect()` distinguishes them).
- **Skip expired reconnects:** A request whose reconnect deadline passed while queued still uses a live session, but no longer starts a handshake (`timeout_at` polls the connect future before the timer, and that first poll was enough for rmcp to send `initialize`).
- **Connect errors (`src/server/connect_errors.rs`):** reqwest's URL is stripped via `without_url()` while keeping the cause chain (refused, DNS, status). Bearer, `--header`, and URL secrets (query, username, password, Basic values) are redacted in one longest-match pass (`static_credential_secrets` in `src/transport.rs`). If redaction fails, the text becomes `SAFE_UPSTREAM_FAILURE`. Configuration errors show `--url` without userinfo, query, or fragment.
- **Metrics:** A tool call that fails because connecting failed is counted as a failed call under the requested tool name.
- **Known limits:** Request errors on an open connection still pass through as before. Quoted usernames and query values under 4 characters are not redacted if echoed alone. Two partially overlapping secrets (`ab-cd` and `cd-ef` in `ab-cd-ef`) can leave the tail of the second visible. A `--header` without a colon is still shown in its configuration error.

### T2 learnings
- Mutation testing confirmed: pre-fix fails B1, B2, B3, late-failure, and OAuth 404 tests; never evicting or re-enabling replay fails B1/B2; unconditional eviction fails both late-failure tests; evicting on any error fails `upstream_errors_keep_*`.
- `rustqual` matches type names across the whole workspace: a test struct named `Proxy` triggered a violation in `harnx-proxy-auth`, cleared by renaming to `StdioProxy`.
- `rustqual`'s `srp_module` stops counting production lines at the first line whose trimmed text starts with `#[cfg(test)]` (outside block comments), so test modules must be declared after production code.
- `// qual:allow(coupling, deh)` must sit directly above the downcast.
- `shutdown_remote` must not hold the `connecting` lock while the session closes, or new requests hang instead of failing with `"shut down"` (covered by `shutdown_awaits_established_upstream_cancellation`).
- Paused-clock tests cover the 10s reconnect deadline and unlimited first connect. `refused_connection_keeps_url_secrets_out` asserts `"for url"` is absent so removing `without_url()` is caught even when literal redaction hides the secret.

### T2 problems and notes
- After an upstream restart while the proxy is idle, the first request fails with the 404 revealing the lost session, and the next reconnects (avoiding that would require replay, forbidden by S2).
- Plain (non-OAuth) request errors on an open connection still forward upstream text as before; only connect errors gained redaction.

### Verification (PR 2)
- Verified on `632de19d1` (only `docs/development/quality.md` changed afterward in `d4e8a7eac`; rebased cleanly onto `cc87e4c34` with identical patches): `cargo build --workspace`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test` (345 passed, affected package), `cargo xtask quality` (0 added), `python3 scripts/check_changesets.py`.

### Knowledge maintenance (PR 2)
- Updated `docs/development/quality.md` (`### Code quality gate`) to note that `srp_module` stops counting production lines at the first trimmed line starting with `#[cfg(test)]`, verified against pinned `rustqual = "=1.8.3"`.
