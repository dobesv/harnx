# Adopt standard output bounds across remaining tool gaps

**Status:** All tasks completed/closed (T1, T2, T4, and T5 delivered on branch; T3 fulfilled upstream by PR #3404).

## Summary

Fix windowed fetch truncation in #3398, then close the four other confirmed gaps: Exa search/fetch, plans lists, synchronous `session_prompt`, and model `fs_ls`/`fs_find`. Implement and verify one slice at a time, starting with fetch. Use each surface's existing recovery mechanism rather than forcing every tool through an attachment wrapper.

## Issue

Primary: https://github.com/dobesv/harnx/issues/3398

## Context

### Goals and Non-Goals

- **R1 — Fetch:** Explicit window arguments must not silently lose content. Preserve selection semantics, retain the full transformed source when content is omitted and retention is available, and return a bounded selected preview with truthful recovery information.
- **R2 — Exa:** Apply standard policy to both Exa tools, retaining complete oversized results when possible and bounding complete responses.
- **R3 — Plans:** Bound all three list operations while preserving ordinary item shapes, valid script JSON, reliable cursor traversal, and explicit recovery when a page cannot advance (reconciled to merged PR #3404 contracts: compact serialized envelope budgets, longest advancing whole-record prefix/cursor recovery, first-line body previews, structured-only script JSON, explicit retry diagnostic, and full body recovery via getters).
- **R4 — Delegation:** Bound synchronous completed `session_prompt` responses and sibling `session_new` results through their shared path, using the existing async response-budget convention. Normal omitted child-response content is recoverable through history; synthetic termination text and metadata-only overflow have explicit separate behavior.
- **R5 — Filesystem:** Bound model directory/search listings by actual post-attestation serialized bytes without returning partial paths or corrupting progress-location discovery.
- **R6 — Delivery:** Strictly sequential implementation and verification: T1 -> T2 -> T3 -> T4 -> T5.

Keep fitting, uncut results unchanged unless a notice is necessary to disclose deliberate selection. Preserve fetch and filesystem script output contracts. Do not change image/error behavior, introduce generic configuration knobs, redesign transport, perform a release, or fix adjacent #3332, #3374, or #2984 without a demonstrated blocking dependency.

### Decisions and Design

**Common invariant:** Measure the actual serialized response envelope at the boundary being fitted, including escaping, annotations, summaries, notices, and metadata. Recovery information must identify the original source and never invent a CID or claim retention when storage failed. Do not modify persisted originals.

**Fetch contract:** Keep full transformed text until presentation (for JSON, complete pretty-printed JSON). Preserve explicit character/start/length and line/byte selection semantics. When selection omits content, retain the complete transformed text when policy/session/storage allow, even if the selected window itself fits the response budget. Extend shared `ResultLimits` narrowly to distinguish retained original from derived preview without generating full-source structural coordinates from window-local text. Preserve `ResultShape::Raw`, source-boundary `start_index` continuation where exact, minimal-floor fallbacks, and unchanged script stdout/stderr behavior.

**Exa contract:** Initialize policy/storage and contextual session ownership via the established factory pattern, apply `normalize_tool` to complete results for both tools, enable `structured-preview`, preserve fitting results and upstream errors, and use standard no-retention fallbacks.

**Plans contract (reconciled with PR #3404):** Use `bounded::MAX_RESULT_BYTES` (131,072) with positive `max_output_bytes` overrides and `on_overflow: "error"`. Emit longest advancing whole-record prefix using the actual compact serialized `CallToolResult` envelope (structured-only JSON in script mode, pretty JSON text in model mode), 200-char first-line body previews, scoped storage-key cursors, retry diagnostics when no advancing page fits, and full body recovery via `get_plan`/`get_task`/`get_note` or `attachment_read`.

**Delegation contract:** Apply the completed-response guard to both synchronous `session_prompt` and `session_new` via `termination::result_value`, sharing a narrow response-field fitter with async observation (`RESULT_MAX_BYTES = 131,072`, `response_truncated: true`). Preflight minimal caller identity before dispatch (reserving the generated session ID size bound when no child session ID is yet allocated); emit a bounded `ToolInvokeError::Recoverable` diagnostic on metadata-only post-turn overflow without mutating metadata; recover omitted normal child replies via `session_load(session_id=<returned session_id>)` without inventing `prompt_id` or claiming verbatim recovery for synthetic termination text; preserve blocked/no-response behavior.

**Filesystem contract:** Use an FS-owned, per-invocation, in-process one-use presenter applied at the actual post-attestation serialized `CallToolResult` boundary (131,072 bytes) across shared MCP, native NATS, and `FsServer`. Keep fitting legacy model results and script outputs unchanged; pick the longest whole-row prefix in original order with truthful notices separating byte-withheld rows from count/scan limits; defer `find` `discovered_locations` until the chosen final prefix and merge before journal first-winner CAS; reject delivery outside `CallToolResult` when required valid metadata plus minimum truthful facts-only notice cannot fit; document existing newline/`[` filename parser ambiguity without broadening scope.

## Tasks

- [x] **T1: Fix windowed fetch retention and bounded presentation** — `COMPLETED`
  - Summary: Implemented original/derived-excerpt separation (`TextExcerpt` / `ResultLimits::preview_tool_excerpt`) in `harnx-toolset-server` and full transformed-source retention plus `model_output::Selection` across all six fetch tools in `harnx-fetch-tools`. Script golden bytes unchanged. Verified independently by Argus and cumulative gates.
- [x] **T2: Adopt standard output policy for Exa** — `COMPLETED`
  - Summary: Integrated `OutputPolicyFlags`, `run_toolset_main_with_factory`, `structured-preview`, and `ResultLimits::normalize_tool` for `web_search_exa` and `web_fetch_exa` in `harnx-exa-tools`, with deterministic wiremock and NATS JetStream tests, docs, and changeset. Verified independently by Argus.
- [x] **T3: Bound plans list pages with explicit oversized-item recovery** — `COMPLETED` (fulfilled upstream by PR #3404)
  - Summary: Initial conflicting T3 patch was dropped after user scope override and concurrent-branch conflict analysis; subsequently reconciled and independently verified by Argus against merged PR #3404 (`feat: harmonize plans read limits and explicit overflow errors`), which covers all three list tools (`list_plans`, `list_tasks`, `list_notes`), storage-key prefix pagination, structured-only script JSON, error diagnostics, and getter recovery.
- [x] **T4: Bound synchronous child-session responses with history recovery** — `COMPLETED`
  - Summary: Extracted shared UTF-8 serialized-envelope prefix fitter (`response_fit::response_prefix`) used by both async observation and synchronous `session_new`/`session_prompt` completion (`completed_output::fit` in `termination::result_value`), added preflight identity checks (updated in PR review fix to reserve `generated_session_id_size_bound()` for unallocated children) and bounded post-turn metadata-overflow diagnostics, and verified `session_load` suffix recovery. Verified independently by Argus and delta review.
- [x] **T5: Bound model filesystem listings without clipping paths** — `closed`
  - Summary: Implemented FS-owned whole-row presenter and invocation-scoped one-use completion slot (`listing_presentation`) measuring post-attestation serialized `CallToolResult` bytes across shared MCP, native NATS, and `FsServer`; deferred `find` progress locations until final prefix before journal CAS; added facts-only minimum fallback and outer delivery-level failure on impossible metadata envelopes; fixed portable Windows test fixtures, canonical root comparison, long-TMPDIR listing-budget test oracles, and exact-count notice matching (`!preceding.is_ascii_digit()`); updated docs and changeset. Approved by Aristarchus after focused fixture, delta, and exact-count follow-up reviews.

## Decisions and learnings

### Architecture and Implementation Learnings

1. **Fetch original vs. derived preview separation:** Windowed fetch calls must retain the complete transformed source (e.g., full pretty-printed JSON or full transcript/page text) before applying character windowing, sanitization (`sanitize_output_text`), and caller byte clipping. Derived windows must never emit structural outline IDs or byte offsets claiming to index the full attachment; instead `TextExcerpt` / `preview_tool_excerpt` stores the full source and emits excerpt-local bounds alongside a separate full-source attachment link and source-derived `start_index` continuation when contiguous selection survives fitting.
2. **Exa contextual ownership:** Exa needed `run_toolset_main_with_factory` and `SessionRef::new` context validation so JetStream retention works over NATS while MCP stdio/HTTP modes degrade cleanly without storage. Note that `Cid::owner()` returns a hashed storage key rather than a path, so tests assert `cid.session()` fields.
3. **Plans reconciliation (#3404):** Rather than merging conflicting singleton-stub/duplicate-script-JSON changes, rebasing onto merged PR #3404 preserves upstream's 200-char first-line previews, structured-only script JSON, `KeyPage::bounded`, and getter recovery without redundant work.
4. **Synchronous delegation bounds and preflight ID reservation:** Both `session_prompt` and `session_new` share `termination::run_prompt` / `result_value`. Reserving metadata and truncation fields first prevents silent identity/title/termination mutation; preflighting identity before `prepare_sync` avoids side effects when minimal identity cannot fit; post-completion metadata overflow returns a bounded `Recoverable` diagnostic instead of retrying. For unallocated children, `preflight_prompt` must reserve `generated_session_id_size_bound()` (derived from `encode_timestamp_session_id(u32::MAX)`, a fixed 6-char base64url ID repeated across three result fields for +18 bytes) rather than `""`, preventing a child reservation from passing preflight only to fail post-turn metadata fitting.
5. **Post-attestation filesystem listing bounds:** Early T5 drafts bounded `CallToolResult` inside the handler before `mcp.rs` / NATS completion inserted execution-context provenance into `_meta`, causing near-cap responses to overshoot 131,072 bytes. Moving fitting to a one-use task-local presenter slot (`listing_presentation`) applied *after* real provenance attestation solves this cleanly across shared MCP, native NATS, and bespoke `FsServer` (and accounts for legacy rmcp `resultType` stripping). Deferring `find` `discovered_locations` until the winning prefix is chosen prevents speculative/withheld paths from leaking into progress or replay. An exceptional facts-only minimum notice (omitting optional narrowing advice) is attempted before falling back to a fixed, identity-free outer delivery failure when valid required metadata alone leaves no room.
6. **Cross-platform test fixtures, long temp roots, and documentation reconciliation:** Real-filesystem tests targeting Windows must avoid literal `\` and `"` in on-disk filenames (keeping escaping tests in pure selector/unit suites), and Windows `find` tests must account for `without_verbatim_prefix` during globbing causing `collect_found_paths` to return plain absolute paths rather than `\\?\`-prefixed temp roots. In addition, listing-budget tests running under long or symlinked `TMPDIR` roots (e.g., Windows CI runners) must canonicalize expected roots in progress assertions and verify whole-row prefixes + `"{removed} withheld for response size"` across all content blocks (since `ls` compact summaries can keep all rows with `0 withheld` in `content[1]`), checking that any matched notice occurrence starts at output index 0 or after a non-ASCII-digit character so shorter counts like `1 withheld` cannot match `11 withheld`. Documentation in `docs/development/testing.md`, `docs/development/tool-servers.md`, and `docs/nats/tool-results.md` was updated accordingly.

### Verification and Review Summary

- **Code review:** Aristarchus issued final `APPROVE` on initial delivery code (`65f6d7f22`), an `APPROVE` delta review on PR #3430 review fixes (`00c7aa678`: `generated_session_id_size_bound()` preflight reservation and `listing_budget` test oracle fixes), and `APPROVE` on the test-only exact-count notice follow-up (`475f308fc`).
- **Automated checks:**
  - On `475f308fc`: `HARNX_TEST_SANDBOX=light cargo nextest run -p harnx-fs-tools` (**236 passed, 1 skipped**), `cargo fmt -p harnx-fs-tools -- --check`, `cargo clippy -p harnx-fs-tools --all-targets -- -D warnings`, and `git diff --check` passed.
  - On `00c7aa678` vs `3f62c5be6`: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, affected `cargo nextest` (**9,731 passed, 9 skipped**), and `cargo xtask quality` (0 added) all passed.
  - Earlier cumulative baseline checks (`683446421`): 9,729 passed, 9 skipped, 0 failed; changed-test stress runs (`--stress-count=20`) passed across T1, T2, T4, and T5; `python3 scripts/check_changesets.py` and `git diff --check` passed.
- **Known environment caveats:** Linux checks ran under `HARNX_TEST_SANDBOX=light` (unprivileged user namespaces / full `bubblewrap` denied on host), with system `protoc` and pinned `nats-server` 2.15.3. No local Windows or macOS execution was performed; platform compatibility relies on source audit and CI.
