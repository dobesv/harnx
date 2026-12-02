# harnx-mcp-remote: register directly on NATS in all auth modes

Make harnx-mcp-remote register directly in NATS by default in every auth mode (none, bearer/header, mTLS, OAuth client credentials), with --mcp-stdio to opt back into the stdio proxy, so harnx no longer needs harnx-mcp-bridge in front of it.

## Summary
Today `harnx-mcp-remote` registers itself as a NATS tool server only in native per-user mode (`--credentials-key-file`). In every other mode (URL only, `--bearer-token`/`--header`, mTLS, `--oauth-token-url` client credentials) it runs as a stdio MCP proxy, and harnx has to wrap it in `harnx-mcp-bridge` to turn MCP back into a NATS tool server. The crate already contains nearly everything it needs to serve NATS directly.

This change makes NATS registration the default in all modes. A new `--mcp-stdio` flag keeps the existing stdio proxy for stdio hosts such as Claude Desktop. That matches the other native toolsets (`harnx-toolset-server` runner, `harnx-openapi-tools`). It is an intentional breaking change for anyone who runs the binary as a stdio server and doesn't add the new flag.

## Issue
https://github.com/dobesv/harnx/issues/3194

## Context
### Goals and Non-Goals
Goals:
- **R1 (user decision):** When `--credentials-key-file` is absent, the binary registers its upstream tools as a NATS tool server by default. All callers share one process-wide upstream credential, exactly as in today's bridge-wrapped setup.
- **R2 (user decision):** A new `--mcp-stdio` flag selects today's stdio proxy (`RemoteProxyServer`, `src/server.rs`). Its behavior is unchanged, including lazy connect and the client-credentials secrecy rules.
- **R3:** Every non-native auth mode works in NATS mode, with the same credential policy the stdio path enforces today:
  - URL only;
  - `--bearer-token` (including the plaintext-HTTP gate and `--insecure` semantics);
  - `--header` (including an `Authorization` header), with unrelated MCP headers preserved;
  - mTLS (`--tls-*`);
  - `--oauth-token-url` client credentials, with its endpoint/header checks, proxy-disabled builder, separation of token-request headers from MCP-request headers, and token refresh plus one retry after a 401.
- **R4:** The client-credentials secrecy boundaries carry over to NATS mode:
  - the stderr log filter is forced to `harnx`;
  - `rmcp`/`reqwest`/`hyper`/`hyper_util` are excluded from OTLP (`OTEL_EXCLUDED_TARGETS`);
  - no upstream URL appears in startup logs;
  - upstream JSON-RPC errors and connect failures are replaced with the static `SAFE_UPSTREAM_FAILURE`;
  - an upstream `is_error` result keeps its failure flag and envelope, but its content is replaced with `SAFE_UPSTREAM_FAILURE`, matching stdio behavior.

  In bearer/header modes, secret values are removed from upstream error text through `UpstreamAuth::redact`. That covers the bearer token and every value supplied through `--header`, since custom headers often carry API keys.
- **R5 (bridge parity, agent choice):** Users who drop the bridge must not lose:
  - `--enable-tool <glob>` filtering, enforced on admission (calls to filtered tools are rejected, not just hidden);
  - result-size limiting with attachment overflow, following `BridgeToolset::invoke_with_context`;
  - forwarding of the upstream `instructions_template` from the upstream peer info `meta` (`harnx:instructions_template`) into the published registration.
- **R6:** Native mode (`--credentials-key-file`) is unchanged and keeps rejecting process-wide credentials. These combinations are usage errors:
  - `--credentials-key-file` with `--mcp-stdio`, because native mode has no stdio form;
  - `--enable-tool` with `--mcp-stdio` or with native mode, so the flag is never silently ignored.
- **R7:** The docs, the `harnx validate` offline message and a changeset describe the new default and how to migrate.

Non-goals:
- `--mcp-http`.
- `--list-tools` or live `harnx validate` listing for harnx-mcp-remote (possible follow-up).
- A `--max-result-bytes` flag.
- #1391 (supervisor startup timeout) and #2958.
- Per-user identity in shared mode.
- Following `tools/list_changed`. The tool catalog is fixed at startup, as with the bridge today, and a restart refreshes it.
- Any change to `harnx-mcp-bridge`, which stays for real stdio MCP servers.

Expected behavior examples:
- Under a harnx worker, `harnx-mcp-remote --url https://mcp.example.com/mcp --bearer-token $T --name example` registers tool server `example` in `harnx_tool_registry` with the upstream's tools. A NATS call reaches the upstream with `Authorization: Bearer $T`. The registration carries the package and config identity the worker set (`HARNX_SERVER_PACKAGE`, `HARNX_SERVER_CONFIG`) and is routable by the worker.
- `harnx-mcp-remote --mcp-stdio --url ...` behaves exactly as `harnx-mcp-remote --url ...` does today.
- `harnx-mcp-remote --url ... --name x` started by hand without `HARNX_SERVER_SCOPE` exits non-zero with the existing `scope_from_env(StandaloneMode::McpStdio)` message, which tells the user to run with `--mcp-stdio`. That message appears even when `HARNX_NATS_URL` is also unset, because scope is checked before NATS.
- Without `--name` or `HARNX_MCP_REMOTE_NAME`, shared mode exits with a usage error saying a tool-server name is required, or that `--mcp-stdio` should be used for stdio hosts. It must not reuse native mode's `<server>_connect` wording.
- If the upstream is unreachable or the token exchange fails at startup, the process exits non-zero before registering. In client-credentials mode the diagnostic is static and contains no URL or secret.
- After the upstream drops its MCP session, the call that hit the loss fails and is not replayed. The next call transparently reconnects and succeeds.

### Decisions and Design
**User decision:** NATS is the default and `--mcp-stdio` opts out (R1, R2). The rejected alternatives were (a) NATS only when `--name` is set and (c) an explicit opt-in flag. The user accepts that this breaks stdio users.

**Selection order in `async_main`**
1. Parse CLI flags and check the R6 mode conflicts. Nothing else runs before dispatch.
2. `--credentials-key-file` → native mode (unchanged).
3. `--mcp-stdio` → existing stdio path (unchanged).
4. Otherwise → new shared NATS mode.

The R3 credential-policy checks run lazily in stdio mode, on the existing path in native mode, and eagerly as a preflight in shared NATS mode before contacting NATS or the upstream.

**Logging, telemetry, metrics and healthz**
- Shared NATS and stdio share logging/telemetry initialization, including the `harnx` stderr filter, `OTEL_EXCLUDED_TARGETS`, and a static startup log/span with no URL in client-credentials mode.
- Readiness switches on once the registration/subscriptions connect.

**Credential construction & Shared toolset**
- Reuses stdio validation and HTTP-client construction (`transport::build_shared_upstream`), wrapping auth in `Arc<dyn UpstreamAuth>` (`StaticHeaderAuth` for plain/bearer/header, existing client-credentials provider for OAuth).
- Shared mode uses `reinit_on_expired_session = false` so a failed call is never replayed on `SessionExpired`.
- Single-flight reconnect in `SharedUpstream` (`SessionSlot` with generation-tagged invalidation).
- Startup diagnostic precedence: credential preflight → `--enable-tool` globs → `--name`/`HARNX_MCP_REMOTE_NAME` → `HARNX_SERVER_SCOPE` → `NatsEndpoint::from_env()` → upstream connect (8s) and list (10s total budget) → register.
- Serves one global registration via `harnx_toolset_server::serve_with_config`, applying `FilteredToolset`, `ResultLimits`, and forwarding `harnx:instructions_template`.

## Tasks

| Task | Status | Notes |
| --- | --- | --- |
| T1: Shared NATS mode, `--mcp-stdio` flag, mode selection and tests | closed | Implemented in `crates/harnx-mcp-remote/src/shared_nats{,/upstream,/toolset}.rs`, `transport.rs`, `cli.rs`, `main.rs`, `native/*`, `tests/it/shared_nats/*` |
| T2: Docs, validate message and changeset | completed | Updated READMEs, `docs/*`, `tool_listing.rs`, `tool_names.rs`, `.changeset/mcp-remote-nats-default.md` |

## Decisions and learnings

- **OAuth MRTR `input_required` challenges withheld in shared mode:** Matches stdio (`RemoteProxyServer` fails `InputRequiredResult` via rmcp and maps it to `SAFE_UPSTREAM_FAILURE`). `SharedToolset::input_required` returns `ToolInvokeError::Recoverable(WITHHELD_INPUT_REQUEST)` in client-credentials mode and sets `mrtr_capable = false` on the registration, while non-OAuth shared mode forwards presentable challenges and redacts credentials from unusable challenge text.
- **Credential redaction and error isolation:** `StaticHeaderAuth::new` validates the bearer token upfront (failing with a static error if invalid), redacts bearer tokens, `Bearer <token>` forms, and all `--header` values (covering UTF-8 and tab-separated token forms). In client-credentials mode, `safe_tool_error()` constructs a fresh error without upstream `_meta`, `structuredContent`, or `content`, and failed reconnects share `last_failure` with waiting callers.
- **Call-path seams and connector negotiation:** `dispatch_call` in `native/toolset/transport.rs` exposes unflattened `CallFailure` variants before string flattening, enabling generation-tagged session-loss classification. `connect_upstream<H: ClientHandler>` avoids introducing `Principal::Ownerless`. `ClientLifecycleMode::Auto` probes `server/discover` before `initialize`, so mocks requiring `mcp-session-id` headers must reject `discover`.
- **Cross-platform CI and test harness:** Integration module `tests/it/shared_nats.rs` is gated `#[cfg(unix)]` because it uses Unix-only `client_credentials::telemetry` and `kill -s TERM`, keeping Windows `cargo nextest archive` compiling cleanly. `spawn_proxy_client_rejected` now embeds stderr drained to EOF to avoid races when preflight rejections exit quickly under load.
- **Quality gate and review:** `shared_nats` was split into `upstream.rs` and `toolset.rs` and test preambles consolidated into `tests/it/shared_nats/scenario.rs` so `cargo xtask quality` reported 0 added/made worse and 1 resolved. Addressed 4 review cycles and received Aristarchus APPROVE at cycle 5; T1/T2 verification passed (`harnx-mcp-remote` 218/218 tests, 20x stress on `shared_nats::`, `harnx-runtime` config_check 124/124, workspace clippy, `cargo fmt --all --check`, `check_changesets.py`). Durable contributor learnings were reconciled into `docs/development/tool-servers.md`, `docs/development/testing.md`, and `crates/harnx-mcp-remote/AGENTS.md`.
