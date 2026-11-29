# harnx-openapi-tools: session/user ID headers (#3067), close #3068

## Summary

Add opt-in `--session-id-header <NAME>` and `--user-id-header <NAME>` request headers to `harnx-openapi-tools` populated from trusted invocation context; close #3068 as already implemented by #3063.

## Issue

- https://github.com/dobesv/harnx/issues/3067 (implement)
- https://github.com/dobesv/harnx/issues/3068 (close as done; no code)
- Parent: https://github.com/dobesv/harnx/issues/3044 (out of scope)

## Context

### Goals and Non-Goals

- G1: New opt-in CLI flags `--session-id-header <NAME>` and `--user-id-header <NAME>` on `harnx-openapi-tools`. Neither has a default. Without a flag, no identity is injected for that slot (an ordinary spec header of the same name stays subject to existing policy).
- G2: When configured, every outbound API request made for a tool invocation carries the header with a value from the trusted `ToolInvocationContext`:
  - session header = `ToolInvocationContext.invoking_session.session_id` (local correlation ID, `SessionRef.session_id`), not `parent_session_id`/storage key and not the agent name.
  - user header = `ToolInvocationContext.user_id`.
- G3: If a context value is absent, empty, or non-header-safe (MCP-hosted calls, anonymous sessions), that header is omitted. No error, no empty header. This holds even if the spec marks that header required; the upstream may then reject the call.
- G4: Values never come from model-authored arguments. Configured identity names are removed from the tool schema shown to the model, and a call supplying one (any casing) is rejected before any API request.
- G5: Close #3068 with a comment explaining it shipped in #3063.
- Non-goals: inbound TLS on the `--mcp-http` listener; client identity on `--spec-url` fetches; identity on the OAuth token-endpoint request; runtime config schema changes; changes to how the worker stamps identity; changes to `transport.rs`/`limits.rs` mechanisms.

### Decisions and Design

- Override `Toolset::invoke_with_context` on `Dispatcher`; pass the two optional IDs into the shared `Dispatcher::run` / `prepare` path; plain `invoke` shares the same path with no identity. Keep public `prepare_request` context-free.
- Insert identity headers into the prepared request before the existing `TRACE` and header-budget checks.
- At dispatcher construction, validate identity names in `dispatch/identity.rs` and add normalized identity names to `HeaderPolicy.protected` before validating `--allow-header`, so schema shaping and `canonicalize_headers` rejection apply and a same-name `--allow-header` is a startup error.
- Startup fails on invalid header names, names exceeding 256 bytes, identical `--session-id-header` and `--user-id-header` (case-insensitive), or collisions with `--header`, `--allow-header`, blocked transport/encoder headers, client-owned headers (`Accept`, `Accept-Encoding`), or spec-declared credential header slots. Malformed-name and length-limit errors name the flag and reason without echoing raw argv input; `build_dispatcher` preserves `ConfigErrorKind::IdentityHeader` diagnostics even when `--spec-patch` is used.
- `TRACE` is blocked whenever either identity flag is configured, even if the call has no identity.
- Empty, missing, or non-portable values (non-ASCII, control bytes, or leading/trailing whitespace) are omitted; non-portable values log a warning naming the header without the value. Inserted values call `set_sensitive(true)` to mask `HeaderMap` debug output while traveling on the wire; values are not response-redacted.
- Identity headers go only to API operation requests (preserved across OAuth 401 GET/HEAD/OPTIONS replays) and are absent from OAuth token requests and spec fetches.

## Tasks

- [x] T1: Close #3068 as already implemented — commented on https://github.com/dobesv/harnx/issues/3068 and closed as completed (outbound mTLS shipped in #3063 via `--tls-cert`, `--tls-key`, `--tls-ca`).
- [x] T2: Identity headers for `harnx-openapi-tools` (#3067) — implemented CLI flags, validation, context extraction, TRACE/budget/replay handling, integration and hosting tests, documentation (`crates/harnx-openapi-tools/README.md`, `docs/configuration-guide.md`, `docs/tool-credentials.md`), and `.changeset/3067-openapi-tools-identity-headers.md`.

## Decisions and learnings

- Identity logic lives in a dedicated `crates/harnx-openapi-tools/src/dispatch/identity.rs` module (separated from `dispatch/headers.rs` to satisfy `rustqual` module size/cohesion limits). `blocked_model_header` is shared as `pub(super)` from `headers.rs`.
- `DispatchConfigError` carries `ConfigErrorKind` (`Operator` vs `IdentityHeader`) so `cli.rs::build_dispatcher` skips `--spec-patch` error masking for identity-header errors.
- `is_portable_header_value` checks visible ASCII (interior spaces allowed) with no leading or trailing whitespace on top of `HeaderValue::from_str`.
- `client_owned_header` rejects `accept` and `accept-encoding` at startup so `reqwest` defaults cannot populate an identity header slot on identity-less calls.
- Added sensitivity unit test in `identity.rs`, startup/CLI tests in `tests/it/cli_startup.rs`, dispatch tests in `tests/it/dispatch_identity.rs`, and NATS/MCP hosting tests in `tests/it/hosting/identity_hosting.rs`.
- Documented deployment trust prerequisites (NATS publish ACLs and verified HTTP ingress identity sources), privacy/redaction boundaries, and exact omission/validation semantics across CLI help, crate README, configuration guide, tool credentials guide, and changeset.
- Note: shared git config lock in the parent git directory is read-only; push without `-u` (`git push origin <branch>`) and avoid commands that modify git config.
