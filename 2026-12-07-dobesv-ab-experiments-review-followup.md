# Named A/B experiments for agent configuration

Add one optional named baseline/variant experiment per agent. New root sessions receive a durable, evenly allocated cohort on first activation; new subagents inherit their parent's cohort. Variant settings apply through existing jaq patch machinery, and assignment and effective treatment are exposed in session metadata and OpenTelemetry spans.

## Issue

https://github.com/dobesv/harnx/issues/3255

## Context

### Goals and Non-Goals

- **R1 Configuration:** Support a named variant patch for model, tools, instructions and other patchable settings. Baseline uses ordinary configuration. Allocation is fixed 50/50.
- **R2 Sticky lifecycle:** Assign before first worker activation prepares tools or executes the agent. Pin original label and arm across turns, resumes and restarts. Removing the matching definition or changing its label uses ordinary configuration without changing historical assignment. Reintroducing the original label permits its currently configured variant again. Later experiment labels enroll only eligible new sessions.
- **R3 Group inheritance:** New child sessions inherit parent's label/arm unchanged. Apply child variant only when its label matches; otherwise use ordinary configuration without joining another experiment. Resuming an existing child preserves its state.
- **R4 Visibility:** Public session metadata/history inspection exposes label and both baseline/variant arms. Agent-turn and model-request spans expose assignment plus whether a variant was applied, permitting Tempo comparison without parent-span joins.
- **R5 Compatibility and safety:** Use compatible extensions and existing patch/model/runtime-state/caller safeguards. Tool demand and execution use one effective treatment per activation. Invalid effective configuration does not silently run baseline.

Handoffs remain ordinary new root sessions that enroll independently; existing targets keep their state. Multivariate/concurrent experiments per session, weighted allocation, manual assignment controls, frontend configuration discovery, TUI work, dashboards, and statistical platforms are out of scope.

### Design Summary

#### Agent Declaration

Add optional `experiment` (`label` and string-or-list jaq `patches`) to `AgentConfig` and `AgentFrontMatter` in `crates/harnx-core/src/agent_config.rs`, reusing `$user` patch globals and load-time validation with nonblank string labels.

#### Protected State and Lifecycle

Store `_experiment` inside the already-protected `dev.harnx.session_properties` extension outside `PROPERTY_DEFINITIONS` and public custom-name grammar (`is_custom_name` requires ASCII lowercase first character). Custom `properties.experiment` and `dev.harnx.experiment` values remain untouched and untrusted.

Envelope `{ "value": <state>, "inherit": <boolean> }` uses states `pending`, `none`, or `assigned` (`label`, `arm`: `baseline` | `variant`). Only `assigned` has `inherit: true`; generic `inherited()` omits `_experiment` so trusted create-only child code stamps it explicitly, while `inherited_identity()` keeps omitting it so handoffs do not propagate cohorts. `_experiment` is excluded from custom-property quota counting (old writers may count it as one extra custom property).

#### Once-Per-Activation Preparation

After `prepare_activation_control`, load metadata and baseline definition once into `PreparedActivationAgent`. If state is `pending` and baseline loads, settle via narrow fenced CAS (`settle_pending_experiment`) with live lease revalidation. On metadata/store failure, stop and await the control listener before releasing the lease. Build per-session config once (baseline -> overrides -> matching variant -> caller patches), validate the composed result (preserving unknown-fallback warn/skip), capture setup errors in `agent_setup` for durable `SessionTurn::run` reporting, and derive tool server demand from the same prepared config.

#### Trusted Create-Only Inheritance

Derive parent session exclusively from authenticated `ToolInvocationContext` (`invoking_session` / `invoking_session_id`), rejecting conflicting hidden `__harnx_parent_session_id` inputs. Defer generated-child initialization, experiment stamping, and child patches behind the create-only reservation boundary in `create_or_read_metadata` and `reserve_invocation_session_id`. Existing records and same-invocation retries skip parent reads; `ReservationStatus::Own` confirms reserved activity before returning. Explicit-ID race and failure-recheck winners pass `verify_creation_claim`.

#### Telemetry

Carry `ExperimentTelemetry` (`label`, `arm`, `applied`) on active config and export `harnx.experiment.label`, `harnx.experiment.arm`, and `harnx.experiment.applied` on `invoke_agent`, `llm_call`, and `chat` spans (including retries and helper requests) while omitting them for `pending`, `none`, and legacy sessions.

## Tasks

- [x] **T1: Define experiment configuration and protected session state** (`COMPLETED`)
  - Added `experiment` declaration to `AgentConfig` and `AgentFrontMatter`, internal `_experiment` property helpers, revision-1 `pending` default for new roots, terminal child stamping, validation, and public/raw write rejection.
- [x] **T2: Prepare one committed effective treatment per activation** (`COMPLETED`)
  - Added fenced `settle_pending_experiment` with live lease validation, single `PreparedActivationAgent` shared across tool demand and execution, control-listener stop/join before lease release on store failure, and variant-before-caller patch composition.
- [x] **T3: Inherit cohort only at trusted new-child creation** (`COMPLETED`)
  - Shared trusted-parent derivation, deferred generated-child initializer work behind reservation existence checks, stamped revision-1 child state, preserved `verify_creation_claim`, and added race/recovery fault tests.
- [x] **T4: Verify public visibility, export traces and document operation** (`COMPLETED`)
  - Verified `_experiment` visibility in HTTP extensions and session metadata/load projections, exported span attributes across turn/request/retry/helper paths, and documented configuration, lifecycle, projections, rollout, and recovery.

## Decisions and learnings

- **Storage collision safety:** Earlier drafts considered a standard `experiment` property or `dev.harnx.experiment` namespace, both of which were already publicly writable. Storing `_experiment` inside `dev.harnx.session_properties` leverages existing namespace protection and public custom-name rules while preserving backward compatibility for old readers and writers.
- **Validation edge cases:** Serde internally tagged unit enum variants ignore unknown extra fields even with `deny_unknown_fields`, so `ExperimentState` uses custom deserialization with empty-struct variants for `Pending` and `None`. `serde_yaml` also coerces numeric labels to strings unless JSON-string typing is checked explicitly.
- **Activation & lease fencing:** `patch_guarded_if_changed_checked` revalidates live lease ownership before initial and `WrongLastRevision` retry updates; `harnx_nats_common::cas::checked::update_checked` guards transport-recovery resends as well, and checks the deadline before sleeping `RESEND_DELAY`.
- **PR #3267 review & post-merge follow-up:**
  - Post-merge commit `033463121` tightened recovery and test reliability: `ReservationStatus::Own` runs `confirm_own` so replayed creates repair missing reserved activity; `control_listener_absent` retries on `tokio::time::error::Elapsed`; broker-backed tests in `experiments.rs`, `registry_ttl/recovery.rs`, `activation_agent_tests.rs`, `nats_session_properties.rs`, and `session_name.rs` skip cleanly when `nats-server` is absent; `registry_ttl/recovery.rs` uses a 2s JetStream timeout and relational count assertions; `docs/agents/delegation.md` notes the 4096-byte metadata cap; and `settled_metadata_variables_pass_through_when_agent_declares_none` verifies variable rebinding when no experiment is declared.
  - Documentation follow-up aligned child metadata CLI guidance on `harnx info session <agent-name> <session-id> --format json` in `docs/agents/delegation.md` and `docs/agents/experiments.md`.
- **Verification & rollout caveat:** Upgrade creation writers and workers before enabling `experiment` blocks. Old writers preserve `_experiment` but count it against their 32-custom-property limit.
