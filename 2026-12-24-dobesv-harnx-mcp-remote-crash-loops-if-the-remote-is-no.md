# harnx-mcp-remote: keep running and retry when NATS or the upstream is unavailable at startup

## Summary
Stop `harnx-mcp-remote` (shared NATS mode) crash-looping in k8s: retry startup NATS connect and upstream catalog load with capped backoff, register once both succeed.

In its default shared NATS mode, `harnx-mcp-remote` exits non-zero if the upstream MCP server can't be reached during startup. The reported crash loop happened in Kubernetes: the server ran in its own pod, exited whenever the upstream was unreachable, and kubelet restarted it with CrashLoopBackOff. Under `harnx-worker` alone, the tool server's 15-second registration timeout still applies. This change keeps the process running. It retries both the startup NATS connection and the upstream connection with a capped exponential backoff, and it registers its tools on NATS once both are available. After startup the behaviour doesn't change. Upstream failures already come back to callers as recoverable tool errors, and the next call reconnects.

## Issue
https://github.com/dobesv/harnx/issues/3704

## Context

### Goals and Non-Goals
Goals:
- **R1.** In shared NATS mode, an unreachable or failing upstream at startup doesn't make the process exit. It logs the failure and retries.
- **R2.** Retries use capped exponential backoff with no attempt limit: first delay 1s, doubling up to a 60s cap.
- **R3.** Once a startup attempt succeeds (connect, initialize, list tools), the process registers on NATS exactly as it does today, including `--enable-tool` filtering and `--tools-list-patch` patches.
- **R4.** SIGTERM/SIGINT during the retry phase ends the process promptly with exit status 0 and no registration, covering both the backoff sleep and an in-flight attempt.
- **R5.** Retry log lines must never contain credentials. Upstream attempts log exactly the text `startup_error` produces today (redacted chain, or fixed `OAUTH_STARTUP_FAILURE` text plus allowlisted `oauth_connect_detail`). NATS attempts log a fixed message with an allowlisted kind label only.
- **R6.** Failures that happen before any connect call still exit non-zero immediately (`MessagePatches::from_flags`, `build_shared_upstream`, `compile_enable_globs`, `server_name`, `scope_from_env`, `NatsEndpoint::from_env`). Errors returned by `endpoint.connect()` or `SharedUpstream::startup` are retried.
- **R7.** Docs describe the new behaviour and a changeset is added.
- **R8.** An unreachable NATS server at startup also retries forever with the same backoff, logging and shutdown handling, moving on to the upstream retry loop only once NATS is connected.

Non-goals:
- Registering before the tool catalog is known, or placeholder tools (Option B rejected).
- Re-listing the catalog after a reconnect, or following `tools/list_changed` in shared mode.
- Changes to native mode (`--credentials-key-file`) or stdio mode (`--mcp-stdio`).
- Changes to `harnx-toolset-server`, `harnx-runtime`'s `ToolServerSupervisor`, or a shared workspace backoff crate.
- New CLI flags or env vars for backoff tuning.

### Design and Key Decisions
- **D1 (user).** Option A: stay alive, retry with backoff, and register only after the upstream's catalog has loaded. Option B (register immediately with errors) was rejected.
- **D2.** Every network-phase failure is retried, including HTTP 401/403, OAuth token-endpoint errors and TLS failures.
- **D3.** Stdio-mode dead-connection eviction stays out of scope for a follow-up issue.
- **D4.** Keep each upstream startup attempt bounded by the existing `STARTUP_BUDGET` (10s) with no overall deadline.
- **D5.** Create the shutdown cancellation token before the NATS connect and pass the same token to `serve_with_config`. Every `select!` is `biased` with shutdown first. Re-check `shutdown.is_cancelled()` after the upstream loop succeeds before calling `serve_with_config`.
- **D6.** Hard-coded backoff constants (no hidden test-only env knob was needed).
- **D7.** Each failed attempt logs one `warn` line with the redacted reason (or allowlisted NATS kind) and next delay; success after earlier failures logs one `info` line.
- **D8.** Every failed startup attempt is followed by a fresh upstream session on the next attempt. Final implementation calls `open()` directly in `startup_catalog` and installs the session into `SessionSlot` only after `tools/list` succeeds, so serving-only reconnect logs stay unconditional on `lease()`.
- **D9 (user).** Startup NATS connect also retries forever with backoff. Leave `crates/harnx-nats-common` unchanged; outer loop lives in `shared_nats.rs`. NATS warnings use a fixed allowlisted-kind formatter (`ConnectErrorKind`'s constant `Display`, `recovery deadline exceeded`, or `other`), never the URL or error chain.
- **Health checks.** `/healthz` stays 503 throughout both retry phases and turns 200 inside `serve_with_config`. Documented that `/healthz` must be used as a readiness probe, not a liveness probe.

## Tasks

### PR 1: Retry shared-mode NATS connect and upstream startup with backoff instead of exiting
- [x] **T1: Shared-mode startup retry loop, with tests and docs** (`closed`)
  - Implements R1–R8 per D1–D9; acceptance criteria A1–A8.
  - Files: `crates/harnx-mcp-remote/src/shared_nats.rs`, `crates/harnx-mcp-remote/src/shared_nats/retry.rs`, `crates/harnx-mcp-remote/src/shared_nats/toolset.rs`, `crates/harnx-mcp-remote/src/shared_nats/upstream.rs`, `crates/harnx-mcp-remote/Cargo.toml`, `crates/harnx-mcp-remote/tests/it/shared_nats{,.rs,/fixture.rs,/lifecycle.rs,/secrecy.rs,/startup_retry.rs,/upstream.rs}`, `crates/harnx-mcp-remote/README.md`, `docs/configuration/tool-servers.md`, `docs/development/testing.md`, `docs/development/tool-servers.md`, `docs/healthz.md`, `docs/nats/recovery.md`, `docs/nats/workers.md`, `docs/tool-credentials.md`, `.changeset/mcp-remote-startup-retry.md`.
  - Acceptance verified: A1 (upstream fail then recover with filter/patch), A2 (fresh session after list error and list timeout past `STARTUP_BUDGET`), A3 (bearer/OAuth secrecy across retries and NATS formatter boundary unit test), A4 (SIGTERM/SIGINT exit 0 during sleep, held `initialize`, and held NATS connect without INFO, plus paused-clock unit test), A5 (NATS absent at start past inner 15s `retry_until` window, then recovers), A6 (`NatsEndpoint::from_env` invalid env fails fast), A7 (backoff doubling and cap unit tests), A8 (no regressions).

## Decisions and learnings

### Implementation decisions
- No test-only knob was needed: A2(b) exercises the real 10s `STARTUP_BUDGET`, and A5 waits out the real 15s NATS recovery window.
- `SharedToolset::start` became synchronous `SharedToolset::new(name, upstream, catalog, CallPolicy)`; the retried part is `SharedUpstream::startup`.
- After review, `startup_catalog` calls `open()` directly and returns the connection; `startup` installs it into `SessionSlot` (`install_session`) only after `tools/list` succeeds. This replaced an earlier `serving` flag and `discard_startup_session` helper and kept `lease()` log gates unconditional. Mutation-tested by forcing a refused `initialize` after a failed listing and asserting no serving-phase reconnect/session-lost log lines appear.
- Worker-timeout reality corrected in docs: `SupervisorLauncher::start` treats any entry in `unregistered` at `TOOL_STARTUP_TIMEOUT` (15s) as a failed launch and drops the supervisor (killing the child). `retry_unregistered` currently has no callers outside tests. Docs now note that the retry fully helps standalone deployments and only covers dependencies that return within 15s under `harnx worker`. No `harnx-runtime` behavior change was made.
- NATS warnings print only `ConnectErrorKind`'s `Display` label, `recovery deadline exceeded`, or `other`—never the error chain, because `async-nats` errors can carry URLs with credentials.
- A5 accepts either `IO error` or `recovery deadline exceeded` depending on where `retry_until`'s 15s deadline lands.
- A4 covers SIGTERM during backoff sleep, SIGTERM during held `initialize`, and SIGINT during held NATS connect (accepted TCP listener never sending `INFO`).

### Implementation learnings
- Retry helper lives in `crates/harnx-mcp-remote/src/shared_nats/retry.rs` (`retry_with_backoff`, `Backoff`, `nats_retry_warning`, `upstream_retry_warning`). Warning text is formatted before `log::warn!` so unit tests observe formatter calls even without an installed logger.
- `NatsEndpoint::connect` has its own 15s `retry_until` window for IO/DNS/timeout errors, so the first outer `NATS connect attempt 1 failed` warning appears ~15s after launch; A5 uses a 60s wait timeout.
- Test fixture additions: `Broker::on_port`, `Launch::command_at`/`spawn_at`, `Remote::wait_for_stderr`, `is_running`, `signal`, `exit_within`; `MockUpstream` gained `list_count`, `fail_list` (HTTP 500 on `tools/list`), and `list_gate`.
- New integration tests live in `crates/harnx-mcp-remote/tests/it/shared_nats/startup_retry.rs`; A6 (`invalid_nats_environment_exits_without_retrying`) lives in `lifecycle.rs` alongside `run_bare`.
- `stalled_tool_listing_at_startup_is_retried_on_a_new_session` takes ~11s per run (real 10s `STARTUP_BUDGET`); `nats_absent_at_startup_is_retried_until_it_registers` takes ~17s.
- Workspace builds on this host need `PROTOC=/usr/bin/protoc` when vendored protoc fails with EACCES.

### Problems resolved
- **A5 ephemeral port reuse flake**: first 20x stress run hit 1 failure where the port returned by `free_port()` was reused before `Broker::on_port(port)` started. Fixed by `hold_refusing_port()` keeping a bound, non-listening `tokio::net::TcpSocket` until just before `Broker::on_port(port)` starts. Re-stressed 40/40 passing; pattern documented in `docs/development/testing.md`.
- **rustqual `repeated_match`**: exhaustive `match ConnectErrorKind -> &'static str` was grouped with `harnx-structure` `Format` matches. Replaced with `ConnectErrorKind`'s constant `Display` implementation and allowlist assertions in `retry::tests::nats_warning_*`.
- **rustqual `long_function`**: `shared_nats::run` exceeded 60 lines; split into `connect_nats` and `load_catalog` (keeping the post-listing `shutdown.is_cancelled()` check).
- `cargo xtask test` runs affected packages only (`harnx-mcp-remote`, 320 tests).

### Verification
- Pre-submit on rebased head (`2c771553b` base): `cargo build --workspace`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test` (320/320 `harnx-mcp-remote`), `python3 scripts/check_changesets.py` OK, and `--stress-count=20` on the 12 new/changed timing-sensitive tests (20/20 each). Earlier `cargo xtask quality` reported 0 added/worse findings.

### Knowledge maintenance
- Added `hold_refusing_port` guidance to `docs/development/testing.md` (`### Ephemeral ports in child-process tests`).
- Note: a stale doc comment on `ToolServerSupervisor::unregistered` in `crates/harnx-runtime/src/nats_worker/tool_supervisor.rs` and the bind-and-drop port pattern in `crates/harnx-nats-common/tests/it/lazy_connection.rs` were noted as out-of-scope follow-ups.
