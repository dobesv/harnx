# jaq message patches for harnx MCP adapters

**Summary:** Protocol-level jaq patches (`--tools-list-patch`, `--tool-call-patch`, `--tool-result-patch`) applied per MCP message in `harnx-mcp-bridge` and `harnx-mcp-remote` (native and proxy), via a new `harnx-jaq-patch` crate.

## Overview

Operators need to adapt an upstream MCP server's tools without writing a wrapper. The motivating case is the Pendo MCP server, where almost every tool takes a `subId` argument that should be hard-coded per deployment and hidden from the model.

This plan adds three repeatable CLI flags to the harnx MCP adapters. Each takes a `jaq` expression that rewrites one MCP protocol message on its way between harnx and the upstream server:

- `--tools-list-patch <JAQ>` rewrites each `tools/list` result page received from the upstream.
- `--tool-call-patch <JAQ>` rewrites each `tools/call` request params object just before it is sent upstream.
- `--tool-result-patch <JAQ>` rewrites each `tools/call` result received from the upstream.

Supported adapters:
- `harnx-mcp-bridge`;
- `harnx-mcp-remote` native (NATS) mode;
- `harnx-mcp-remote` stdio proxy mode.

The hooks sit at harnx's own call sites around the typed `rmcp` client calls (`list_tools`, `call_tool`), serializing the typed request or result to JSON, running `jaq`, and deserializing back into the same `rmcp` type.

## Issue

https://github.com/dobesv/harnx/issues/3196

## Goals and Non-Goals

Goals:
- **R1.** All three flags work in `harnx-mcp-bridge`, `harnx-mcp-remote` native mode, and `harnx-mcp-remote` proxy mode.
- **R2.** Protocol-level semantics: each patch receives one MCP message as JSON and returns a replacement message of the same type, with no extra context variables.
- **R3.** Per-message execution: list patches run on each `tools/list` response page independently, call patches once per outgoing `tools/call` request, and result patches once per completed `tools/call` result.
- **R4.** Hardened evaluator (`harnx-jaq-patch`): no process exit, no `env`/I/O builtins or `import`/`include`, bounded expression/document sizes and depth, and sanitized errors/logs that never echo expression text or message contents.
- **R5.** Loud failures, never silent pass-through of unpatched messages.
- **R6.** Documentation, commented Pendo example, changeset, and tests.

Non-goals:
- Adapter-side tool catalog or dropped-tool admission enforcement (blocking a call uses a call patch that errors).
- Aggregating pages before patching or adding pagination where the adapter does not already paginate.
- Validating tool names across messages or reconciling patches with stored registrations.
- Hooks for other MCP methods (prompts, resources, notifications, MRTR challenge responses).
- Changes outside the MCP adapters or CPU/time limits on trusted operator patches.

## Tasks

- **T1 (`closed`):** New crate `crates/harnx-jaq-patch`; rebuild `crates/harnx-openapi-tools/src/spec_patch.rs` on it.
- **T2 (`completed`):** Bridge support in `crates/harnx-mcp-bridge` and schema override support in `harnx-mock-mcp`.
- **T3 (`completed`):** `harnx-mcp-remote` support for both native NATS mode and stdio proxy mode.
- **T4 (`completed`):** Documentation (`docs/configuration/tool-servers.md`, `docs/tool-credentials.md`, `docs/cli/tools.md`, adapter READMEs, developer docs), commented Pendo example (`example_config/tool_servers/pendo-token.yaml`), and `.changeset/mcp-adapter-jaq-patches.md`.

## Decisions and learnings

### Architecture and design decisions
- **Protocol-level per-message hooks at the typed `rmcp` boundary:** Earlier drafts considered proxy-side catalogs, page aggregation, dropped-tool enforcement, and registration reconciliation, which were dropped at the user's direction in favor of low-level per-message JSON round trips into the typed `rmcp` types.
- **Separate `harnx-jaq-patch` crate with no `harnx-*` dependencies:** Keeps CI `cargo xtask affected` selection narrow for subsequent edits (`harnx-jaq-patch`, `harnx-openapi-tools`, `harnx-mcp-bridge`, `harnx-mcp-remote`, `harnx-runtime`, `harnx`), rather than placing the evaluator in `harnx-core`. Note that adding a workspace crate edits root `Cargo.toml`, which causes `guppy` determinator to select `--workspace` on that diff.
- **Credential protections run before `--tool-result-patch`:** Native `redact_value` runs on the original upstream result before the result patch (and `serialize_result` redacts again afterwards); proxy client-credentials `safe_tool_error()` is decided on the original `isError` before the result patch runs. MRTR challenges and protocol errors are not patched.
- **Native pagination and cursor loop guard:** Native `list_all_tools` follows the patched page's `nextCursor` and tracks visited cursors per listing (`CursorsSeen`) to fail on cursor cycles without quoting the cursor value. Config changes apply on the next upstream listing (connect or `list_changed`), while recovery republishes the stored catalog.
- **Sanitized logging and metrics:** Failure warnings log only the sanitized error and configured server name (or `remote MCP proxy`), never the requested tool name or payload values. Proxy locally rejected calls use the fixed `"unknown"` tool metric label.
- **Bridge cancellation:** `patch_unless_cancelled` rechecks the cancellation token after running the call patch and before dispatching upstream.
- **Patch literal exposure:** Documented that patch expressions live in CLI `args` and are not a secret channel (visible in process `argv`, `--diagnose`, and `rmcp` trace logs).

### Evaluator and `jaq` 3 learnings
- **`jaq` 3 null-path assignment:** Unlike `jq`, `jaq` 3.0 errors on `null | .a = 1` or `{} | .a.b = 1` with `"cannot use null as iterable"`. Examples and Pendo config use `((.arguments // {}) + {subId: "..."})` and `(.annotations // {})` when optional fields may be omitted.
- **Bounded depth and stack-safe teardown:** `val_to_json` pairs `serde_json` recursion-limit disabling with `check_document` (128-level limit) so depth 128 succeeds and depth 129 reports `TooDeep`. Output depth is checked via explicit-stack `val_depth` before `Display`/parse, and rejected/extra outputs (including `foreach`/comma aliases) are freed with iterative `drop_flat` after dropping the `jaq` output iterator.
- **Hardened `fromjson`:** Replaces `jaq-json`'s `fromjson` with a string/escape-aware depth pre-scan bounded by `MAX_PATCH_DOCUMENT_DEPTH`, stopping at the first parse error (`values_until_error`) and returning static error text.

### Testing and quality learnings
- **Warning log tests:** Drive library types (`BridgeToolset`, native `Lifecycle`/toolset) rather than CLI binaries when asserting `log::warn!` output so `main.rs` stderr printing cannot mask missing logger calls, and scan all captured warnings for forbidden sentinels.
- **Nextest groups and quality gate:** Bridge `message_patches::serving::` and remote `native::message_patches::` tests run in `broker-e2e`/`broker-e2e-local` nextest groups. Splitting `diagnostics.rs` in bridge, unifying fixture `Recorder` state, and using `anyhow::ensure!` resolved `rustqual` findings (`0 added or made worse`).
- **Follow-ups noted:** Calling `harnx_core::require_nextest()` inside the warning capture helpers, scanning all captured warnings in native `assert_patch_warning`, OTLP/trace filtering of patch-injected arguments, and credential-bearing JSON keys in native results remain tracked outside this change.
