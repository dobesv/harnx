# harnx-mcp-remote: register directly on NATS in all auth modes

**Summary:** Make `harnx-mcp-remote` register directly in NATS by default in every auth mode (none, bearer/header, mTLS, OAuth client credentials), with `--mcp-stdio` to opt back into the stdio proxy, so harnx no longer needs `harnx-mcp-bridge` in front of it.

**Issue:** https://github.com/dobesv/harnx/issues/3194

## Overview

Today `harnx-mcp-remote` registers itself as a NATS tool server only in native per-user mode (`--credentials-key-file`). In every other mode (URL only, `--bearer-token`/`--header`, mTLS, `--oauth-token-url` client credentials) it ran as a stdio MCP proxy, and harnx had to wrap it in `harnx-mcp-bridge` to turn MCP back into a NATS tool server.

This change makes NATS registration the default in all modes. A new `--mcp-stdio` flag keeps the existing stdio proxy for stdio hosts such as Claude Desktop, and `--enable-tool <glob>` adds bridge-parity tool filtering in shared NATS mode. This is an intentional breaking change for callers running the binary as a stdio server without `--mcp-stdio`.

## Goals and Non-Goals

Goals:
- **R1:** When `--credentials-key-file` is absent and `--mcp-stdio` is not set, register upstream tools as a NATS tool server by default. All callers share one process-wide upstream credential.
- **R2:** `--mcp-stdio` selects the existing stdio proxy (`RemoteProxyServer`), with unchanged behavior including lazy connect and client-credentials secrecy rules.
- **R3:** Every non-native auth mode (URL-only, `--bearer-token`, `--header`, mTLS `--tls-*`, `--oauth-token-url` client credentials) works in NATS mode with the same credential policy as stdio, with `Policy::none()` redirects in shared mode.
- **R4:** Client-credentials secrecy boundaries carry over to shared NATS mode: `harnx` stderr log filter, `OTEL_EXCLUDED_TARGETS`, origin-only startup log (no query/path/userinfo), static `SAFE_UPSTREAM_FAILURE` on upstream errors and `is_error` results (keeping only `isError: true`), and withholding MRTR `input_required` challenges. Bearer and `--header` modes redact secret values across string values and `structuredContent`/`_meta` keys, and guard forwarded MRTR challenges.
- **R5 (bridge parity):** `--enable-tool <glob>` admission filtering, `ResultLimits` attachment overflow, and `instructions_template` forwarding from upstream peer info `meta`.
- **R6:** Native mode (`--credentials-key-file`) keeps rejecting process-wide credentials. `--credentials-key-file` + `--mcp-stdio` and `--enable-tool` + (`--mcp-stdio` or `--credentials-key-file`) are usage errors.
- **R7:** Docs, `harnx validate` offline message, and changeset describe the new default and migration.

Non-goals: `--mcp-http`, `--list-tools` / live `harnx validate` listing, `--max-result-bytes`, supervisor startup timeout (#1391) and #2958, per-user identity in shared mode, following `tools/list_changed`, or changing `harnx-mcp-bridge`.

## Design

- **Three-way dispatch in `main.rs`:** `--credentials-key-file` → native mode; `--mcp-stdio` → stdio proxy; otherwise → shared NATS mode. Stdio and shared NATS share logging (`log_origin` HTTP(S) origin only), telemetry, metrics, healthz, and credential validation/HTTP client construction (`build_shared_upstream`).
- **Startup order in `shared_nats::run`:** compile `MessagePatches::from_flags` (`--tools-list-patch`, `--tool-call-patch`, `--tool-result-patch`) → `build_shared_upstream` credential preflight → `--enable-tool` globs → `--name`/`HARNX_MCP_REMOTE_NAME` → `HARNX_SERVER_SCOPE` (`StandaloneMode::McpStdio`, hinting `--mcp-stdio`) → `NatsEndpoint::from_env()` → NATS connect → upstream connect/list (`CONNECT_TIMEOUT` = 8s, `STARTUP_BUDGET` = 10s, inside `ToolServerSupervisor`'s 15s window) → registration.
- **Session recovery:** `reinit_on_expired_session` is `false` for shared NATS mode so a call hitting session loss never replays upstream. `SharedToolset::call` detects session loss before flattening errors, invalidates the generation-tagged `SessionSlot`, and fails with `SESSION_LOST_MESSAGE`. The next call reconnects in-process under a single-flight `Mutex<SessionSlot>`, sharing any failed reconnect error across concurrent waiters.
- **Message patches parity:** Shared NATS mode applies `--tools-list-patch` via `list_all_tools`, `--tool-call-patch` via `dispatch_call`, and `--tool-result-patch` via `patched_result` (redacting before and after the patch; client-credentials mode swaps `is_error` results to `safe_tool_error()` before patching).
- **Redaction and challenge guards:** `json_redaction.rs` redacts string values everywhere and object keys inside `structuredContent` and `_meta` (with collision suffixes checked against credentials, dropping entries after 64 unsafe candidates and logging one aggregated warning per result). `shared_nats/challenge.rs` redacts display text in forwarded challenges and withholds any challenge whose `url` (checked fail-closed across raw, form `+`→space, and up to 3 percent-decoding rounds) or `dataModel`/action `context`/non-display A2UI fields contain a credential.

## Tasks

- [x] **T1: Shared NATS mode, `--mcp-stdio` flag and mode selection** (completed)
  - Implemented `crates/harnx-mcp-remote/src/shared_nats{,/upstream,/toolset,/challenge}.rs`, CLI flags/conflicts in `src/cli.rs`, three-way dispatch in `src/main.rs`, `StaticHeaderAuth` in `src/native/upstream_auth.rs`, `connect_upstream` in `src/native/upstream_connector.rs`, and `dispatch_call` / `patched_result` / `json_redaction.rs` in `src/native/toolset/`.
  - Updated existing stdio integration tests with `--mcp-stdio` at stdio-serving sites and added NATS integration suite `tests/it/shared_nats/` plus `transport/shared_redirect_tests.rs`.
- [x] **T2: Docs, validate message and changeset** (completed)
  - Updated `crates/harnx-mcp-remote/README.md`, `crates/harnx-mcp-server/README.md`, `crates/harnx-script/README.md`, `docs/tool-credentials.md`, `docs/configuration/tool-servers.md`, `docs/configuration/validation.md`, `docs/healthz.md`, `docs/nats/workers.md`, `docs/development/script-tools.md`, `docs/development/testing.md`, `docs/development/tool-servers.md`, and `crates/harnx-mcp-remote/AGENTS.md`.
  - Updated `needs_more_than_ci_has` in `crates/harnx-runtime/src/config_check/tool_listing.rs` (and `tool_names.rs` test) to a mode-neutral offline message, and added `.changeset/mcp-remote-nats-default.md`.

## Decisions and learnings

- **User decisions:** NATS registration is the default for all non-native modes and `--mcp-stdio` opts out, rather than gating on `--name` or an opt-in NATS flag.
- **In-process single-flight reconnect:** `tool_supervisor` (`spawn_child_monitor`) removes dead children without respawning, so shared mode must reconnect in-process rather than exiting, and must set `reinit_on_expired_session = false` to avoid replaying failed calls.
- **OAuth MRTR challenge withholding:** Matching the stdio proxy (where `InputRequiredResult` becomes `UnexpectedResponse` and maps to `SAFE_UPSTREAM_FAILURE`), `SharedToolset::input_required` returns `WITHHELD_INPUT_REQUEST` when `client_credentials` is set and marks tools `mrtr_capable = false`.
- **CodeRabbit & review security hardening:**
  - Startup logs name only the `http(s)` origin (`scheme://host:port`) via `main.rs::log_origin` so query/path/userinfo secrets don't leak.
  - `json_redaction.rs` restricts key redaction to `structuredContent` and `_meta` (so protocol keys like `annotations.audience` are never renamed) and drops entries after 64 unsafe suffix candidates with one warning per result.
  - Shared mode enforces `reqwest::redirect::Policy::none()` (stdio keeps its existing default policy for plain/bearer/header and `Policy::none()` for OAuth).
  - Shared challenges outside OAuth (`shared_nats/challenge.rs`) redact display text (`message`, `summary`, and A2UI display fields), withhold challenges containing credentials in `dataModel`, action `context`, non-display surface fields, or `url` (checked across percent-only and form `+`→space decode chains up to 3 rounds, failing closed if still decoding differently), while leaving `key` and `request_state` unchanged (documented).
- **Review & verification:** Passed all review rounds (287/287 nextest tests, 20x `shared_nats` stress run, workspace clippy, `cargo xtask quality` 0 added / 1 resolved, and `scripts/check_changesets.py`).
