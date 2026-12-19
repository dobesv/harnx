# Enforce use_tools at tool execution

Close tool execution loophole described in harnx issue #3558.

- Source: https://github.com/dobesv/harnx/issues/3558

## Goal

Enforce configured `use_tools` restrictions when an agent calls a tool, not only when schemas are supplied. Refuse calls to tools outside the allowed set.

## Steps

1. Research repository instructions, current schema selection and execution paths, related records and history.
2. Implement execution enforcement and focused regression coverage.
3. Run required scoped checks and final review.
4. Reconcile durable knowledge and deliver reviewed branch.

## Repository Knowledge

Key findings: `crates/harnx-runtime/src/config/tool_selection.rs` resolves advertised model tools, while runtime `crates/harnx-runtime/src/tool.rs` previously constructed a broader provider declaration map; `crates/harnx-engine/src/tool.rs::prepare_tool_call` did not enforce model membership. Model context must use exact resolved declarations, with fallback for HITL resume. Inner script calls and operator calls have independent permissions; already-accepted replay must stay intact. `bash_tools` is independent of `use_tools`. Related open issue #2770 describes the same gap; `docs/agents/patches.md` previously mentioned it.

## Implementation Scope

1. Enforce exact model tool membership before dispatch/middleware side effects, using advertised tools from completion input with correct resume fallback.
2. Cover denied registered tools, denied aliases, valid calls, synthesized bash, independent inner/operator authorization, and recovery paths as applicable.
3. Add changeset and update stale documentation describing the loophole.
4. Run required verification pipeline, review, and deliver.

## Tasks

No tasks recorded in this plan.

## Decisions and learnings

### Core enforcement and snapshot semantics
- `crates/harnx-engine/src/tool.rs::prepare_tool_call` enforces exact `ToolMiddlewareOrigin::Model` membership before `work_boundary`, argument parsing, UI event emission, middleware, or provider dispatch. `crates/harnx-engine/src/tool/interaction.rs` threads origin while preserving replay and completed-result short-circuits. `ToolCallNext(Value)` accepts arguments only and cannot rename `call.name` (`crates/harnx-engine/src/tool/middleware.rs`).
- `crates/harnx-runtime/src/config/input.rs::prepare_completion_data` stores `Some(select_tools(...).unwrap_or_default())` in `input.resolved_tools`, reserving `None` for unprepared, resumed, or orphan contexts so an empty prepared completion catalog (`Some(vec![])`) stays empty even if live config or discovery changes later.
- `crates/harnx-runtime/src/tool.rs` resolves exact model-allowed declarations via `Cow` over `input.resolved_tools` when present, or isolated fallback reselection (`fallback_model_tool_selection` over `model_tool_selection_agent` and `model_tool_selection_catalog`) merging discovered canonical declarations without mutating live config. Served route names are merged only for selector collision handling and never authorize raw aliases.
- Rendering declaration maps (`ToolEvalRenderContext::decl_map`) remain broad for display templates and replay formatting, separate from execution authority.
- Synthetic `bash` (`synthesized_bash_inner_tools` in `crates/harnx-runtime/src/config/bash_declaration.rs`) preserves captured helper declarations and reserves leading `BashProvider` dispatch (`BuildToolProvidersParams.model_bash`) ahead of NATS even during cold resume, failing closed when `BashEvalContextSlot` is unavailable instead of falling through to a raw NATS `bash` alias.
- `Inner` (`eval_inner_tool_call`), `Operator` (`eval_operator_tool_call`), and replay (`replay_tool_call`) permissions remain independent of `use_tools`.

### Regression coverage and fixture migration
- Added unit/integration coverage in `crates/harnx-engine/src/tool/tests/model_allowlist.rs`, `crates/harnx-runtime/src/tool/tests/model_permissions.rs`, `crates/harnx-runtime/tests/it/nats_tool_provider/tool_round/selection.rs`, `crates/harnx-runtime/src/config/input.rs`, and `crates/harnx-runtime/src/nats_worker/agent_loop/tool_recovery_tests.rs`.
- Coverage exercises exact selected names, denied registered tools and raw/qualified aliases, zero side effects on denied calls (including malformed arguments), empty snapshot preservation across config changes, synthesized `bash` and cold-resume `BashProvider` slot reservation, independent `Inner`/operator paths, orphan recovery selector isolation, and replay preservation.
- Updated engine, runtime, ACP (`crates/harnx-acp-server/tests/it/nats_integration/interaction_permission/live.rs`), and TUI (`crates/harnx-tui/src/tests.rs`, `crates/harnx-tui/src/tests/delegation_tests.rs`) test fixtures that previously invoked undeclared tools to declare/select the tools under test explicitly.

### Documentation and changeset
- Added `.changeset/enforce-model-tool-selection.md` (`harnx: patch`).
- Updated `docs/agents/tools.md`, `docs/agents/patches.md`, `docs/configuration/identity.md`, `docs/configuration/layout.md`, `docs/development/README.md`, `docs/development/runtime.md` (`### Model tool admission and round snapshots`), and `docs/development/testing.md`.

### Verification and open follow-ups
- Full workspace verification passed on the implementation tree: workspace build, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test` (8690 passed, 8 skipped with cached package), `cargo xtask quality` (0 added/worsened), `python3 scripts/check_changesets.py`, `git diff --check`, and targeted stress runs (runtime 12 tests x 20, ACP live 4 tests x 20, TUI 2 tests x 20). Subsequent docs-only reconciliation passed `git diff --check` and path/symbol/anchor checks.
- Recorded non-blocking follow-ups: reconciling captured synthetic `bash` `inner_tools` helpers with dispatchable implementations after `exclude_provider_served` under raw NATS alias drift, broker concurrency test-name filter alignment, negative `ToolPrompt` discriminator test coverage, and avoiding fallback catalog allocation on known operator/hook contexts.
