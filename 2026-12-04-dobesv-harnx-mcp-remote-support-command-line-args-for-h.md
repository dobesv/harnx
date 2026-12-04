# Support health and metrics CLI arguments consistently in native mode

**Summary:** Resolve dobesv/harnx#3246: native harnx-mcp-remote should honor healthz and metrics command-line arguments consistently.

## Goal

Resolve https://github.com/dobesv/harnx/issues/3246: native `harnx-mcp-remote` must honor `--healthz-addr` and `--metrics-addr` with CLI precedence over environment variables, matching other modes and documented behavior.

## Steps

1. Research root cause, existing modes, history, and test patterns.
2. Carry parsed observability addresses through `NativeConfig` and startup; add focused regression tests covering CLI precedence, env fallback, and invalid CLI input; add patch changeset.
3. Run required repository verification pipeline, including affected nextest tests and timing-sensitive test stress; obtain final review approval.
4. Reconcile durable knowledge if needed and deliver branch.

## Tasks

- [x] **Fix native observability address propagation and add regression coverage** (`closed`): Preserved clap-resolved `metrics_addr` and `healthz_addr` through `NativeConfig` into `native/startup.rs`, added five real-binary integration tests in `native_observability_nats.rs`, preserved Windows `SystemRoot` after `env_clear()`, and added `.changeset/native-observability-cli.md`.
- [x] **Run required verification and obtain final review** (`closed`): Full required verification pipeline passed (workspace build, fmt, Clippy, 292/292 affected nextest tests, 100/100 stress executions on the 5 new NATS observability tests, `cargo xtask quality`, changeset check, and `git diff --check`), and final review approved.

## Decisions and learnings

- **Root cause & minimal fix**: `Cli` (`crates/harnx-mcp-remote/src/cli.rs`) already parses `--metrics-addr` (`HARNX_METRICS_ADDR`) and `--healthz-addr` (`HARNX_HEALTHZ_ADDR`) with clap CLI precedence over environment variables, matching stdio proxy (`main.rs`) and shared NATS (`shared_nats.rs`) modes. `NativeConfig::from_cli` (`crates/harnx-mcp-remote/src/native/config.rs`) omitted those fields and `run_native_inner` (`crates/harnx-mcp-remote/src/native/startup.rs`) reread env vars directly. Forwarding both fields via `NativeConfig` (keeping `from_cli` pure without socket binding) aligns native mode with the other modes.
- **Function-length quality constraint**: Extracted `parse_native_header` in `crates/harnx-mcp-remote/src/native/config.rs` so `NativeConfig::from_cli` stays within `rustqual`'s 60-line production function limit without altering error messages.
- **Regression test coverage**: Added five real-binary tests in `crates/harnx-mcp-remote/tests/it/native_observability_nats.rs` (wired in `tests/it/main.rs`) covering CLI precedence over conflicting occupied env ports, CLI precedence over invalid env values, env-only fallback, and invalid CLI address rejection despite valid env vars. Naming the module with `nats` assigns it to the `broker-e2e` / `broker-e2e-local` nextest groups.
- **Windows isolated-subprocess `SystemRoot` rule**: `harnx-mcp-remote` runs on Windows CI (`.config/ci-platform.filter`). Subprocess tests using `Command::env_clear()` that open sockets fail Winsock initialization (`WSAEPROVIDERFAILEDINIT`) if `%SystemRoot%` is absent. Under `#[cfg(windows)]`, `NativeObservabilityProcess::spawn` restores only inherited `SystemRoot` after `env_clear()`, keeping ambient app, proxy, credential, and telemetry variables cleared. Recorded this pattern in `docs/development/testing.md` and `crates/harnx-mcp-remote/AGENTS.md`.
- **User docs & changeset**: Added `.changeset/native-observability-cli.md` (`harnx: patch`). Existing docs (`docs/healthz.md`, `docs/metrics.md`, `docs/environment-variables.md`) already document CLI precedence over env for native mode.
- **Verification**: Full workspace verification passed after the final code/test change (`cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run -p harnx-mcp-remote` 292/292, 20-iteration stress of the 5 `native_observability_nats` tests 100/100, `cargo xtask quality` 0 added/worsened findings, `python3 scripts/check_changesets.py`, `git diff --check`). Docs-only follow-up verified with `git diff --check`, `cargo xtask affected`, and `python3 scripts/check_changesets.py`.
