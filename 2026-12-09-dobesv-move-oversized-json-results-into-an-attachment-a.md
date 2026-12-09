# Opt-in output policies with retained originals and mixed-content outlines

## Summary

Epic for `dobesv/harnx#3128`: richer outlines (JSON sizes, fenced blocks, NDJSON, mixed prose/JSON), a shared opt-in `OutputPolicy` in `harnx-toolset-server` that keeps the original as an attachment and returns an outline, adopted by `mcp-bridge`, `mcp-remote`, `openapi`, `fetch`, and script tools, plus caps on minor native tools.

## Context and Design

Large tool results were either cut line by line (breaking JSON and dropping middle data) or rejected outright, forcing the model to re-run slow, costly, or side-effecting calls.

This plan makes truncation an **opt-in policy that each wrapper or tool applies to its own results**. When a tool that is costly to re-run truncates, it keeps the full original as a session attachment. The model gets a structural outline plus the `cid:` URL and drills in with `attachment_read` (`select`, `grep`, line and byte ranges). Outlines also cover mixed prose, Markdown and JSON, NDJSON, and fenced JSON/YAML blocks.

### Goals and Non-Goals

- **R1. No central uniform rule.** Tools that already truncate safely (`fs_read`, `attachment_read`, `bash_exec`/`bash_read_exec_log`, session history, subagent `session_load`/`wait`) keep their existing behavior while gaining richer outlines. No runtime-wide offload in `prepare_tool_results_in_place`.
- **R2. Opt-in per wrapper or tool.** Wrappers (`mcp-bridge`, `mcp-remote`, `openapi`) let the operator set a truncation policy applied to exposed tools.
- **R3. Keep the original when re-running is not cheap.** Truncated output from bridges, `openapi`, `fetch`, and script tools is stored as an attachment so the agent does not have to re-run the operation.
- **R4. Policies follow expected output shape.** Tunable (`auto | json | ndjson | markdown | text | raw`) per bridge and per tool-name glob.
- **R5. Operator-fixed policy.** No truncation arguments are injected into wrapped tool schemas for the model in this epic.
- **R6. Query large mixed payloads efficiently.** Outlines include JSON array/object counts and sizes, Markdown ```` ```json ```` / ```` ```yaml ```` fences, NDJSON, and line-start JSON mixed with prose, all addressable with `attachment_read select`.
- **R7. Bounded output and preserved errors.** With no session or storage, output stays bounded as a non-error preview marked `original not retained`; genuine upstream `isError: true` results remain errors.

Follow-up issues filed separately (out of scope here):
- `#3329`: Sandboxed `jaq` queries in `attachment_read`
- `#3330`: Opt-in schema injection of `max_output_bytes` and `on_overflow` per tool glob
- `#3331`: Typed `output:` block in `tool_servers/<name>.yaml`
- `#3332`: Retaining failed runtime `bash` script output (related to `#3127`)
- `#3333`: Mid-line and unfenced JSON segmentation
- `#3334`: Shared `harnx_core::tool_audience` predicate across engine projection, A2UI, and render

### Architecture

1. **D1. Shared format resolution and outlines (`harnx-structure`, `harnx-attachment-tools`):**
   - Single `resolve_format(&FormatHint, source)` used by both `OverflowOutline` and `attachment_read` (`structural_read.rs`). Detection order: strict JSON, YAML, Markdown, NDJSON, mixed.
   - Added `ndjson` and `mixed` to `language` enums and NDJSON MIME types (`application/x-ndjson`, `application/ndjson`, `application/jsonl`, `application/x-jsonlines`) to `TEXT_MIME_TYPES`.
   - Bumped `harnx-structure` index version (`v3-<hash>:N`) so stale IDs are rejected.
   - Added counts and byte sizes to JSON/YAML rows (`array[1234] 56.1 KiB`, `object{12}`), Markdown `code` fence entries with selectable data children (`<fence path>#<JSON Pointer>`), NDJSON stream indexing (`/0`, `/1`, ...), and mixed prose/JSON segmenting.
   - Added `harnx_structure::overflow::preview(source, hint, budget, recover)` returning budget-bounded outlines or head/tail/JSON-summary fallbacks.
   - Removed the 200k syntax-node cap from data formats and enabled JSON Pointer selection past the `MAX_ENTRIES = 10_000` budget for JSON, NDJSON, and mixed payloads (T1b).
2. **D2. `OutputPolicy` (`harnx-toolset-server`):**
   - Added `OutputPolicy` (`max_bytes` default 131072, `shape` default `auto`, `retain` default `true`, `outline` default `true`), `OutputPolicies` with first-match `<GLOB>=key:value,...` overrides, `OutputPolicyFlags` pure parsers, and clap `OutputPolicyArgs`.
   - Gated `harnx-structure` behind optional feature `structured-preview` (head/tail fallback when disabled).
   - Updated `ResultLimits::normalize_tool` so oversized parts retain with shape/detection MIME, advertise only operations supported by that MIME type, keep `isError: false` on aggregate/no-storage/storage-failure fallbacks, and filter user-only content (`harnx_core::tool_audience`) out of previews and retained copies.
3. **D3. Adopters:**
   - `harnx-mcp-bridge` and `harnx-mcp-remote`: wire `OutputPolicyArgs`, enable `structured-preview`, bound `--mcp-stdio` inline, report effective policy in diagnostics, and return exit status `0` from `--call-tool` on oversized successes.
   - `harnx-openapi-tools`: clamp policy caps to `--host-payload-limit` and reply limit, keep 256 KiB download ceiling unchanged, check both pretty and compact+`structuredContent` projections, and retain/preview oversized sanitized results as text-only.
   - `harnx-fetch-tools`: apply `OutputPolicy` to model-facing unwindowed results while keeping explicit window arguments and script-mode output byte-identical.
   - `harnx-runtime` (`ScriptToolProvider`): bound `json`, `mcp`, and `text` outputs at 131,072 bytes via `MediaStore` and `retained_output::OversizedText`, trimming stderr first, removing `structuredContent` on overflow, filtering user-only blocks on `output: mcp`, and keeping `is_error: false` on `output: json`.
   - Minor caps at 131,072 bytes: `plans` `get_*` (renders Markdown preview pointing at `attachment_read` on the plan/item URL), `grep_query` (head/tail + query-narrowing hint), and runtime session metadata tools (retained via `MediaStore`).

## Tasks

- [x] **T1**: Shared format resolution, richer outlines and preview helper (D1, `harnx-structure`) — completed
- [x] **T1b**: Overflow outlines and JSON Pointer selection for large data beyond `MAX_ENTRIES` (10,000) — completed
- [x] **T2**: `OutputPolicy` in `harnx-toolset-server` (D2) — completed
- [x] **T3**: `mcp-bridge` and `mcp-remote` adopt `OutputPolicy` (D3) — completed
- [x] **T4**: `openapi` adopts `OutputPolicy` (D3) — completed
- [x] **T5**: `fetch` tools adopt `OutputPolicy` (D3) — completed
- [x] **T6**: Script tool outputs retain and preview (D3) — completed
- [x] **T7**: Caps for minor native tools (`plans`, `grep`, session metadata) (D3) — completed
- [x] **T8**: Docs, changesets, follow-up issues (`#3329`–`#3334`), and epic `#3128` update — completed

## Decisions and learnings

- **Shared flag parser and clamping:** Hand-written CLI parsers (`openapi`, `fetch`) share `harnx_toolset_server::output_policy::flags::OutputPolicyFlags` (`--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline`, `--tool-result-policy`). `OutputPolicies::clamp_max_bytes` clamps both the default and every override to `--host-payload-limit` and the reply limit.
- **Large data past `MAX_ENTRIES`:** Removing the 200k tree-sitter node cap for data trees and enabling `[profile.dev.package.tree-sitter*] opt-level = 3` keeps multi-megabyte JSON/NDJSON well under the 2 s parse budget, while `data_resolve` resolves JSON Pointers past the 10,000-entry index cap. `data_syntax::adjacent_roots` and `json_scan` token-boundary clamping prevent unseparated NDJSON values from hanging or splitting inconsistently.
- **Security and audience filtering:** Review cycle 1 identified a user-only (A2UI / `audience: ["user"]`) leak through aggregate previews and `output: mcp` script retention, plus an `isError` promotion bug when `output: json` had a data key `"isError": true`. Extracted `harnx_core::tool_audience` so aggregate normalization, `output: mcp` success/failure projections, and trace redaction share the same user-only filter, and restricted `isError` honoring to `output: mcp`. Unparseable or capture-truncated `output: mcp` stdout is never retained and never gets `stdout_original`.
- **Avoiding deterministic orphan uploads and log leaks:** `Normalization::replace_parts` preflights every part with `parts::may_replace` before uploading so multi-part fallbacks to aggregate do not leave orphaned attachments; `preview_text_part` validates the linked replacement fits before `put`. Storage error chains are omitted from warning logs so internal `media/<owner>/<hash>` paths are not leaked.
- **Budget accounting:** `head_tail` preview reserve accounts for both occurrences of omitted-byte counts (`notice` text and `byte_limit`) so serialized previews never exceed budget.
- **Known limits and deferred items:** YAML past 10,000 entries only selects indexed rows; mid-line/unfenced JSON segmentation (`#3333`), sandboxed `jaq` (`#3329`), model-settable argument injection (`#3330`), typed `output:` YAML config (`#3331`), failed `bash` retention (`#3332`), and full engine/A2UI/render audience unification (`#3334`) are tracked in follow-up issues.
- **Verification:** Cycle 3 approved by Aristarchus at `84599d5e9` (subsequent commits are docs-only); post-rebase full workspace verification passed (`check_changesets.py`, `cargo fmt --all -- --check`, `cargo build --workspace --tests`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run` 11,417 passed / 12 skipped, and `cargo xtask quality --base origin/main` with 0 added/worsened and 10 resolved).
