# Harmonize plans read limits and explicit overflow errors

**Summary:** Add shared error overflow mode, configurable plans reads, 16 KiB note/task getter defaults, and first-line list previews while preserving complete-or-error machine reads.

**Issue:** https://github.com/dobesv/harnx/issues/3374
**Branch:** `dobesv/plans_get_note-duplicates-structured-output-and`

## Overview and Requirements

Make plans reads use the existing common output controls, add an explicit shared `on_overflow: error` mode, and reduce routine note/task context consumption. Task and note listings show only the first body line, capped at 200 Unicode scalar values. Note/task getters default to 16 KiB (`16,384` serialized envelope bytes), while `get_plan` and the three list tools default to 128 KiB (`131,072` serialized envelope bytes). Deterministic script and review/publication consumers explicitly request sufficient output budgets and fail rather than process previews.

This fixes #3374's duplicated structured/text response and prevents overflow from silently turning a machine read into successful Markdown.

- **R1 — Explicit overflow failure:** Add `error` alongside `auto`, `head_tail`, and `outline` across existing native `OverflowMode` adopters (`harnx-structure`, `harnx-fs-tools`, `harnx-attachment-tools`, `harnx-bash-tools`, built-in Bash in `harnx-runtime`, and `harnx-plans-tools`). If the requested selection cannot be returned within the budget, fail explicitly without a successful preview.
- **R2 — Plans read controls:** Expose `max_output_bytes`, `head_lines`, `tail_lines`, and `on_overflow` on the six read/list tools, with documented applicability and invalid-combination errors. Keep output parseable and preserve pagination; leave the nine mutation schemas compact and unchanged.
- **R3 — Smaller getter defaults:** `get_note` and `get_task` default to `16,384` serialized-response bytes; `get_plan` keeps `131,072` bytes. Explicit budgets override presentation defaults without bypassing independent transport or resource safeguards.
- **R4 — List previews:** Both `list_notes` and `list_tasks` return the first line of each body (stopping at first LF or CRLF), capped at 200 Unicode scalar values, with no trimming, generated summary, or appended ellipsis. Full bodies remain available through getters.
- **R5 — Reliable machine consumers:** Structured plans responses populate `structuredContent` without duplicating the full serialized JSON in text. Full-data review and publishing consumers pass explicit sufficient budgets and `on_overflow: error` so incomplete reads cannot produce misleading validation.
- **R6 — Preserve boundaries:** Keep final model output bounded (`131,072` bytes), stored note/task shapes unchanged, compact mutation responses intact, and review records' frozen guidance/audit content intact.

## Design Highlights and Delivery Boundaries

- **Shared error semantics:** `OverflowMode::resolve` preserves explicit `error` across script and structural paths. Known capture/decode loss is rejected rather than certified complete. Executed commands whose output overflows after side effects return tool failures retaining status, exit code, `execution_id`, and `read_exec_log` guidance while warning against blind reruns.
- **Getter wire shape & selection:** Line controls (`head_lines`/`tail_lines`) select literal LF-delimited body lines only, preserving terminators and `0` counts. Complete structured responses retain existing document shapes; structured overflow previews use `{status: "preview", preview, recovery}`.
- **Lists and valid pages:** List tools share a `131,072`-byte aggregate response cap, reject non-null `head_lines`/`tail_lines` with guidance to use getters, fit whole-record prefixes in `auto`/`head_tail`/`outline` using underlying storage keys and measured cursor overhead, and fail intact under `error` without shrinking pages.
- **Transport vs. application limits:** The complete-or-error contract covers native handler -> NATS -> shipped script/consumer paths within configured broker/journal ceilings (`1 MiB` stock `max_payload`). The MCP bridge can independently substitute previews, and lossless paging beyond native transport limits remains out of scope.
- **Coordinated rollout:** T2 and T3 ship atomically together; `packages/pantheon/package.yaml` retains `harnx_min_version: "0.37.0"`.

## Tasks

- [x] **T1 (`COMPLETED`) — Add shared explicit overflow failure across native adopters**
  Added `OverflowMode::Error` and schema/resolution priority in `harnx-structure`, and strict complete-or-error paths across `harnx-fs-tools`, `harnx-attachment-tools`, `harnx-bash-tools`, and built-in Bash in `harnx-runtime` (excluding fixed-policy command templates). Independently verified by Argus (9,455 affected tests, 20x20 stress, quality/Clippy/fmt/changeset checks).
- [x] **T2 (`COMPLETED`) — Implement configurable plans reads and concise list bodies**
  Added read controls, `16,384`/`131,072`-byte serialized envelope defaults, literal body-line selection, structured-only `structuredContent` output, shared 200-scalar first-line list previews, and storage-key-aware prefix pagination in `harnx-plans-tools`. Independently verified by Argus after stabilizing timestamp-length list-budget fixture (59/59 plans tests, 280/280 broker stress).
- [x] **T3 (`COMPLETED`) — Migrate full-data consumers and verify actual review helper path**
  Updated complete-read guidance (`clio.md`, `review-records.md`, `aristarchus.md`, `REVIEW.md`), `package.yaml`, and migration docs/changesets to pass explicit `max_output_bytes` with `on_overflow: error`, reject tagged previews/malformed documents, and verify complete-read boundaries via real-NATS script tests (`crates/harnx-runtime/tests/it/bash_script_mode/plans_complete.rs` and `review_scale.rs`).
- [x] **rf-clio (`COMPLETED`) — Review fix: Clio full-task read tool availability**
  Granted `plans_get_task` to Clio (`packages/pantheon/agents/clio.md`) and added production `Config::select_tools` regression coverage in `agent_prompt_rendering.rs`.
- [x] **rf-native (`COMPLETED`) — Review fix: native strict output integrity and distinguishing regressions**
  Fixed strict script-log blank-row loss (`strict_log.rs`), derived strict FS/log metadata bounds from kept rows (`strict_read.rs`, `strict_log.rs`), honored explicit zero budget on strict script attachment reads (`script_result.rs`), and added five distinguishing guard tests.
- [x] **rf-schema (`COMPLETED`) — Review fix: preserve task status in getter output schema**
  Scoped preview `status: "preview"` `const` constraint to the preview `oneOf` arm in `script_schema.rs` so complete task documents retain real task status.
- [x] **review-cycle4-finalize (`COMPLETED`) — Resume cycle4 compact native finalization recovery**
  Completed one-off exact audit replay and hash verification for cycle 4 review artifacts under unchanged broker limits without importing recovery tooling.
- [ ] **review-recovery (`CANCELLED`) — Recover final review with compact server-side artifact persistence**
  Cancelled by user scope correction; isolated `/tmp/plans-read-overflow-controls` worktree WIP excluded from delivery.
- [x] **c4-bash (`COMPLETED`) — Fix native Bash final-envelope budget and strict-path coverage**
  Added opt-in `harnx_toolset_server::delivery_budget::{defer, enforce}` so strict Bash delivery budgets are checked after dispatch strips client provenance and attaches `_meta["dev.harnx.execution_context"]`; added B2/B5/B6 regressions and fixed D1 Darwin/portable clock-width test determinism via dev-only `test-support::set_provenance_time`.
- [x] **c4-helpers (`DONE`) — Cover shipped review helper proposals and strict continuation reads**
  Covered multi-page strict cursor accumulation (104 notes) and review proposal/note handling; standalone file-backed `review_save` helper branches were later retired when upstream `#3399` moved Pantheon reviews to plan notes.
- [x] **c4-reads (`DONE`) — Cover filesystem and attachment strict read failure contracts**
  Added 9 strict-read/grep/byte-page regressions in FS and attachment tests and fixed sparse-grep source-coordinate totals and empty-file parity in `strict_read.rs`.
- [x] **c4-structure (`DONE`) — Cover incomplete structural indexes and unavailable plan outlines**
  Added discriminating tests for strict incomplete syntax index rejection (`harnx-structure`) and unavailable-outline head/tail fallback notice (`harnx-plans-tools`).
- [x] **delivery-integration (`COMPLETED`) — Integrate current main without losing reviewed read or publishing contracts**
  Rebased cleanly onto `origin/main` (`#3397`), resolving `agent_prompt_rendering.rs` by loading installed package config/catalog to assert both native complete-read grants and real shipped `stage_plan_visual` selection.
- [x] **upstream3399-adaptation (`COMPLETED`) — Adapt complete-read migration to upstream plan-note-only review workflow**
  Integrated with upstream `#3399` and `#3400`: preserved upstream removal of file-backed review store and `review_save_*` script helpers, adapted surviving plan-note review/publication prompts (`REVIEW.md`, `shared/{aristarchus,clio,review-records}.md`) to explicit budgets with `on_overflow: error` alongside upstream one-coordinator, root-gap traversal, and scope-change rules, and replaced retired helper tests with `plans_complete.rs` and `review_scale.rs` strict note/list regressions. Independently approved by Aristarchus with zero fresh findings.

## Decisions and learnings

- **User scope & compatibility:** User selected `on_overflow: error`, shared truncation controls on the six plans read/list tools, `16 KiB` note/task getter defaults, and first-line 200-char list previews while preserving complete-or-error machine reads. T2 and T3 ship atomically; `packages/pantheon/package.yaml` keeps `harnx_min_version: "0.37.0"`.
- **Structured-only plans output:** Removing duplicated text serialization in `CallToolResult` prevents 64–128 KiB JSON note bodies from overflowing `131,072`-byte envelopes solely due to envelope doubling. A dedicated 131,072-byte fixture fitting once but not twice verifies this directly.
- **Storage-key cursors for filtered lists:** Task status/tag filters apply per key page; `handlers/pagination.rs` retains actual storage keys alongside emitted items when byte-fitting prefixes so cursors neither skip filtered items nor loop on terminal pages.
- **Post-attestation delivery budgets & clock portability:** Measuring strict Bash serialized size inside the handler missed server provenance added during dispatch. Deferring enforcement into `tool_observation::finalize_execution_context_value` measures the true delivered envelope. Testing exact boundaries across Linux and macOS freezes `worker_received_at` under a dev-only `test-support` feature because Chrono `AutoSi` omits trailing zero fractional groups and Darwin `CLOCK_REALTIME` uses microsecond resolution.
- **Plan-note review workflow alignment:** Upstream `#3399` and `#3400` replaced the file-backed review store and `review_save_*` script tools with plan-note storage and resume/root-gap rules. Preserving those upstream deletions and adapting `REVIEW.md` and shared agent prompts keeps complete-or-error strict reads intact without reviving retired helpers.
- **Verification and pending CI gate:** Post-rebase Linux pipeline against `origin/main` (`628276edad6e509a972541f3e85a352d96dbb8d5`) passed (`cargo build --workspace`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, Python publisher 2/2, affected 9,732/9,732 across 73 binaries with 9 skipped, 120/120 focused stress runs, quality `0 added or made worse, 4 resolved`, changesets/diff checks) and carries composed/focused Aristarchus approvals (equivalent by `git range-diff`, with the `#3401` `Cargo.lock`-only base bump verified by the post-rebase pipeline). Real macOS CI has not run and remains a pending merge gate.
- **Deferred non-blocking items:** Retained unchanged and unwaived: D2 (unconditionally clearing unvetted fallback `_meta` in `delivery_budget.rs`), D3 (stripping internal `harnx:delivery_budget` marker before original-byte retention in `completion.rs`), D4 (validating `grep` regex before empty-file early return in `strict_read.rs`), prior optional issues (e.g., FS image envelope I1), and a doc type-name nit (`InvocationContext` -> `ToolInvocationContext` in `docs/development/tool-servers.md:313`). Excluded `/tmp/plans-read-overflow-controls` recovery WIP.
