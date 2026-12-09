# Call and result templates for OpenAPI and script tools

> Let OpenAPI operations (`x-harnx-call-template` / `x-harnx-result-template`) and `script_tools` entries (`call_template` / `result_template`) declare call/result templates.

## Summary

OpenAPI operations served by `harnx-openapi-tools` and `script_tools` entries couldn't declare `call_template` / `result_template`, so their calls rendered as a bare tool name or a raw argument dump in the TUI/CLI, in the AG-UI `tool_summary` CUSTOM event and in `TOOL_CALL_RESULT.content`. `workflow-bot`'s Slack agents use mostly these two kinds of tools and show `tool_summary` per call in Slack task rows, so ~35 calls showed up as 35 bare tool names. This change lets both kinds declare templates the same way MCP tools do through `_meta`. Everything downstream (rendering, AG-UI projection, MCP `_meta`, NATS registration) already worked; only the two declaration sources needed to stop hard-coding `None`.

## Issue

https://github.com/dobesv/harnx/issues/3301

## Context

### Goals and Non-Goals

Goals:
- **R1 (OpenAPI):** an operation may carry `x-harnx-call-template` and/or `x-harnx-result-template` (string values). They become the tool's `call_template` / `result_template` (`ToolSpec.meta`), so they appear in MCP `_meta`, the NATS KV registration and `harnx-openapi-tools --list-tools --format json`. Operations without either extension keep `meta: None` (no output change).
- **R2 (script tools):** a `script_tools` entry (in `config.yaml` or `packages/<pkg>/script_tools/*.yaml`) may have optional `call_template` and `result_template` string keys, copied into the tool's declaration so the CLI/TUI renders them and `harnx-serve` sends the rendered call as `tool_summary`.
- **R3 (invalid templates):** Script tools fail at config load with the tool name; OpenAPI warns with the tool name and drops the bad template.
- **R4 (docs):** `docs/script-tools.md` documents the new keys, `crates/harnx-openapi-tools/README.md` documents the extensions (including adding them to a third-party spec via `--spec-patch`), `docs/development/tool-servers.md` documents template sources and validation, and a changeset is added.

Non-goals:
- Configurable templates for third-party MCP tools via bridge config (#1348, open; separate).
- Changes to `harnx-serve`, `harnx-mcp-bridge`, `harnx-mcp-remote`, `operator_tools.rs` or `python_tools.rs`.
- Making `harnx list tools` show script tools through the operator path (out of scope).
- Path-item-level or global/default templates; adding the tool name to the template context; changing MiniJinja `UndefinedBehavior::Chainable`.

### Design

- **Shared template validation:** `validate_tool_template(&str) -> anyhow::Result<()>` in `crates/harnx-core/src/tool.rs` compiles templates via `make_template_env().template_from_str(template)` (`UndefinedBehavior::Chainable`). Undefined variables remain valid at compile time.
- **Script tools (`crates/harnx-core/src/script_tool.rs`, `crates/harnx-runtime/src/config/script_tools/view.rs`):** `call_template` and `result_template` (`Option<String>`, `skip_serializing_if = "Option::is_none"`) on `ScriptToolDefinition` and `RawScriptToolDefinition`, validated in `parse_definition` with error `script tool '<name>': <key>: <err>`, and copied into `ToolDeclaration` in `script_tool_declaration`.
- **OpenAPI tools (`crates/harnx-openapi-tools/src/normalize/templates.rs`, `normalize/mod.rs`, `catalog.rs`, `cli/diagnostics.rs`):** operation-level `x-harnx-call-template` and `x-harnx-result-template` are read from `site.operation` after `--spec-patch` (`SchemaCompactor` only strips `x-*` from parameter/body schemas). Non-string or uncompilable templates are dropped per key without dropping a valid sibling or the operation itself, and reported via `NormalizeDiagnostics::template` -> `CatalogDiagnostics` (omitting MiniJinja error text that could quote template fragments, and collapsing to counts under `--spec-patch`).

## Tasks

- [x] **T1: Shared template validation helper** (`crates/harnx-core/src/tool.rs`) — `validate_tool_template` added and verified (`harnx-core` nextest 925/925, fmt/clippy clean).
- [x] **T2: Script tool `call_template` / `result_template`** — `ScriptToolDefinition`, `script_tool_declaration`, unit/runtime tests, and `docs/script-tools.md` updated (`harnx-core` + `harnx-runtime` nextest 4592/4592, fmt/clippy/quality clean).
- [x] **T3: OpenAPI `x-harnx-call-template` / `x-harnx-result-template`** — `normalize/templates.rs`, `Catalog::tool_specs`, sanitized CLI/catalog diagnostics, `README.md`, and integration tests incl. NATS payload size check (`harnx-openapi-tools` nextest 347/347, fmt/clippy/quality clean).
- [x] **T4: Changeset and full check** — `.changeset/tool-call-result-templates.md` added; full affected verification passed (10,596 passed, 12 skipped, 3 slow; build, fmt, clippy, rustqual, `check_changesets.py` clean).

## Decisions and learnings

- **No existing load-time template validation for MCP `_meta`:** MCP adapters (`harnx-mcp-bridge`, `harnx-mcp-remote`) and `nats_tool_provider` pass `_meta` through and warn/fall back at render time; left unchanged to avoid altering MCP behavior.
- **Divergent error handling by source:** Script tool configs are operator-owned and already strictly validated (`deny_unknown_fields`, `output_schema` check), so invalid templates fail config loading and `harnx validate` naming the tool and key. OpenAPI specs are often third-party or patched, so invalid/non-string keys are dropped independently and surfaced via `CatalogDiagnostics` without exposing patched spec details.
- **Documentation reconciliation:** Added `Tool display template sources and validation` to `docs/development/tool-servers.md` as the single developer reference covering all three sources (`script_tools`, OpenAPI extensions, MCP `_meta`).
- **Build environment note:** On systems where the cargo registry mount is `noexec`, `a2a-pb`'s vendored `protoc` fails with permission denied; setting `PROTOC=/usr/bin/protoc` uses the system compiler instead. Integration tests using `nats-server` require the pinned binary on `PATH` or via `NATS_SERVER_BIN`.
