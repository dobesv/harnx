# Call and result templates for OpenAPI and script tools

Let OpenAPI operations (`x-harnx-call-template` / `x-harnx-result-template`) and `script_tools` entries (`call_template` / `result_template`) declare call/result templates.

## Summary

OpenAPI operations served by `harnx-openapi-tools` and `script_tools` entries couldn't declare `call_template` / `result_template`, so their calls rendered as a bare tool name or a raw argument dump in the TUI/CLI, in the AG-UI `tool_summary` CUSTOM event and in `TOOL_CALL_RESULT.content`. This change lets both kinds declare templates the same way MCP tools do through `_meta`. Everything downstream (rendering, AG-UI projection, MCP `_meta`, NATS registration) already worked; the two declaration sources now populate those template fields and validate them.

Issue: https://github.com/dobesv/harnx/issues/3301

## Goals and Design

- **R1 (OpenAPI):** operations may carry `x-harnx-call-template` and/or `x-harnx-result-template` string values, mapped to `ToolSpec.meta` (`call_template` / `result_template`) so they appear in MCP `_meta`, NATS KV registration and `harnx-openapi-tools --list-tools --format json`. Operations without either extension keep `meta: None`.
- **R2 (script tools):** `script_tools` entries (in `config.yaml` or `packages/<pkg>/script_tools/*.yaml`) accept optional `call_template` and `result_template` string keys, forwarded onto `ToolDeclaration`.
- **R3 (invalid templates):** both validate via `harnx_core::tool::validate_tool_template` using `make_template_env()` (`UndefinedBehavior::Chainable`). Script tools fail at config load naming the tool and key; OpenAPI drops invalid/non-string keys independently and reports bounded diagnostics without template text (counts only for `--spec-patch`).
- **R4 (docs & changeset):** `docs/script-tools.md`, `crates/harnx-openapi-tools/README.md`, `docs/development/tool-servers.md`, and `.changeset/tool-call-result-templates.md`.

## Tasks

- [x] **T1: Shared template validation helper** (`completed`) — `validate_tool_template` in `crates/harnx-core/src/tool.rs`.
- [x] **T2: Script tool `call_template` / `result_template`** (`completed`) — `ScriptToolDefinition` / `RawScriptToolDefinition`, `script_tool_declaration`, tests, and `docs/script-tools.md`.
- [x] **T3: OpenAPI `x-harnx-call-template` / `x-harnx-result-template`** (`completed`) — `normalize/templates.rs`, `Catalog::tool_specs`, `CatalogDiagnostics`, integration tests, and `crates/harnx-openapi-tools/README.md`.
- [x] **T4: Changeset and full check** (`completed`) — `.changeset/tool-call-result-templates.md`, workspace build, fmt, clippy, affected nextest, quality gate, and changeset check.

## Decisions and learnings

- **Load-time validation policy:** No load-time template validation existed previously for MCP `_meta` templates (render-time fallback only). For the new sources, script tools hard-fail at config parse (`script tool '<name>': <key>: <err>`) because configs are operator-owned, while OpenAPI tools warn and drop per key through `CatalogDiagnostics` so a bad template in a third-party or patched spec doesn't prevent server startup.
- **Patched spec confidentiality:** OpenAPI template diagnostics omit MiniJinja error messages (which may quote template text) and collapse to `template_diagnostic_count` under `--spec-patch`, never emitting `log::warn!` directly from normalization.
- **Compaction boundary:** `SchemaCompactor` strips `x-*` only from parameter and request-body schemas, not from `site.operation`, so reading `x-harnx-call-template` / `x-harnx-result-template` in `normalize_operation` works directly after `--spec-patch`.
- **Template transport shapes (PR review finding):** Native NATS OpenAPI results pass the raw four-field object `{"status", "headers", "body_encoding", "body"}` on success and `{"is_error": true, "error": "<json>"}` on error. Over MCP (`--mcp-stdio`/`--mcp-http` via `harnx-mcp-bridge` / `harnx-mcp-remote`), `call_tool_result_from_value` wraps the response in `CallToolResult` (`content: [{type: "text", text: ...}]`, `isError: false|true`; `structuredContent` is only populated when `harnx:structured_result` is requested, which the agent loop does not set). Since MiniJinja has no JSON-parse filter, `crates/harnx-openapi-tools/README.md` documents both shapes and branching on `{% if result.content is defined %}`. Future `result_template` docs for native tools hosted over MCP should likewise document the MCP wrapper shape.
- **Build environment:** Use `PROTOC=/usr/bin/protoc` when building in environments where vendored `protoc` in the cargo registry lacks exec permissions.
