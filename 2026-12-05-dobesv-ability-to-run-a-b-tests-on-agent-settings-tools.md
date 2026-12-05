# Named A/B experiments for agent configuration

Plan for issue #3255: sticky session experiment cohorts, agent variant patches, inherited subagent assignments, and OpenTelemetry comparison.

## Summary

Add one optional named baseline/variant experiment per agent. New root sessions receive a durable, evenly allocated cohort on first activation; new subagents inherit their parent's cohort. Apply variant settings through existing jaq patch machinery and expose assignment and effective treatment in session metadata and OpenTelemetry spans.

## Issue

https://github.com/dobesv/harnx/issues/3255

## Context

### Goals and Non-Goals

- **R1 Configuration:** Support a named variant patch for model, tools, instructions and other patchable settings. Baseline uses ordinary configuration. Allocation is fixed 50/50.
- **R2 Sticky lifecycle:** Assign before first worker activation prepares tools or executes the agent. Pin original label and arm across turns, resumes and restarts. Removing the matching definition or changing its label uses ordinary configuration without changing historical assignment. Reintroducing the original label permits its currently configured variant again. Later experiment labels enroll only eligible new sessions.
- **R3 Group inheritance:** New child sessions inherit parent's label/arm unchanged. Apply child variant only when its label matches; otherwise use ordinary configuration without joining another experiment. Resuming an existing child preserves its state.
- **R4 Visibility:** Public session metadata/history inspection exposes label and both baseline/variant arms. Agent-turn and model-request spans expose assignment plus whether a variant was applied, permitting Tempo comparison without parent-span joins.
- **R5 Compatibility and safety:** Use compatible extensions and existing patch/model/runtime-state/caller safeguards. Tool demand and execution use one effective treatment per activation. Invalid effective configuration does not silently run baseline.

User accepted R2 lifecycle, R3 inheritance, and first-activation enrollment instead of creation-time enrollment. Handoffs are excluded from propagation: new handoff targets remain ordinary new root sessions and can enroll independently; existing targets keep their state. No dashboards, statistics, multivariate/concurrent experiments per session, weighted allocation, manual assignment controls, frontend configuration discovery, TUI work or general experimentation framework.

### Architecture and Design

#### Agent declaration

```yaml
experiment:
  label: prompt-v2
  patches:
    - '.model = "alternate-model"'
    - '.instructions = "Variant instructions"'
```

Add optional `experiment` to both `AgentConfig` and `AgentFrontMatter`. Reuse string-or-list patch deserialization, existing `$user` semantics and load-time patch syntax/global validation. Require a nonblank JSON string label. One label identifies a group experiment across agents. Editing patches under the same label does not create a new experiment; use a new label for a distinct trial.

#### Protected state and lifecycle

Use internal key `_experiment` inside the already-protected `dev.harnx.session_properties` extension, outside `PROPERTY_DEFINITIONS` and public custom-name grammar (`is_custom_name` requires ASCII lowercase first character, so `_experiment` is rejected for public writes). Legacy `properties.experiment` text and arbitrary `dev.harnx.experiment` extension payloads remain user-owned and confer no enrollment authority.

State envelope `{ "value": <state>, "inherit": <boolean> }` uses one of:

```json
{"state":"pending"}
{"state":"none"}
{"state":"assigned","label":"prompt-v2","arm":"baseline"}
{"state":"assigned","label":"prompt-v2","arm":"variant"}
```

Set `inherit=true` only for `assigned`; `pending`/`none` use `false`. Exclude `_experiment` from `custom_count()` and generic `inherited()` / `inherited_identity()` so trusted create-only child code handles cohort inheritance explicitly and handoffs do not propagate it.

- New roots get `pending` in the initial KV record (revision 1).
- First activation settles `pending` to `assigned` (50/50) if baseline declares an experiment, otherwise terminal `none`.
- Absent `_experiment` means legacy: never enroll automatically.
- Terminal `none` never later enrolls when configuration is added.
- New children get parent `assigned` state, or terminal `none` for absent/`pending`/`none`. Malformed parent state or parent read failure fails new-child creation rather than choosing a cohort.
- Assigned `label`/`arm` are immutable; definition absence/mismatch does not mutate them.

#### Once-per-activation preparation

Use one prepared activation carrier (`PreparedActivationAgent { metadata, per_session, agent_setup }`):

1. After `prepare_activation_control`, load metadata and baseline definition once. If baseline loads and state is `pending`, settle via fenced CAS (`settle_pending_experiment`) with live lease revalidation (`patch_guarded_if_changed_checked`), sampling candidate once outside retries.
2. Metadata/store failures stop and await `PreparedControl` before failure classification, lease release and delivery disposal. If baseline load fails, leave `pending` untouched and capture the error in `agent_setup`.
3. Build per-session config once with already-loaded baseline and settled metadata (`baseline -> persisted overrides -> matching variant -> caller patches -> final validation`). Setup errors after enrollment retain committed assignment, start zero experiment servers, and flow into durable `SessionTurn::run` errors.
4. Derive tool server demand from the prepared config and pass explicit server list through `prepare_session_services` / `start_session_tool_servers`.
5. Thread prepared carrier through `PreparedActivation`, `SessionExecutionInputs`, and `prepare_session_runtime`, eliminating second metadata/agent reloads.

#### Trusted create-only inheritance

Derive cohort source exclusively from authenticated `ToolInvocationContext` (`invoking_session` / `invoking_session_id`), rejecting mismatched `__harnx_parent_session_id` before normalization. Move the entire generated child initializer path (ordinary inheritance, experiment stamp, child patches) behind the reservation create-only check in `reserve_invocation_session_id_with_initializer` and explicit creation in `create_or_read_metadata`. Every explicit-ID race and failure-recheck winner flows through `child_metadata::verify_creation_claim` before any activity repair or creation-capable transcript open.

#### Telemetry

Carry runtime `ExperimentTelemetry` (`#[serde(skip)]`) on effective `AgentConfig` and export on `invoke_agent`, `llm_call`, and `chat` spans (including retries and `title`/`compaction` helpers without changing helper accounting identities):

- `harnx.experiment.label`: string (assigned label, retained even after config rename/removal)
- `harnx.experiment.arm`: `baseline` or `variant`
- `harnx.experiment.applied`: boolean (`true` only when matching variant patch was applied)

Omit all three fields for `pending`, `none`, and legacy sessions.

## Tasks

- [x] **T1: Define experiment configuration and protected session state** — COMPLETED. Added `experiment` schema to `AgentConfig`/`AgentFrontMatter`, internal `_experiment` property in `dev.harnx.session_properties`, revision-1 `pending` default and supplied terminal stamping, write protection, custom-quota/generic-inheritance exclusion, and legacy `properties.experiment` / `dev.harnx.experiment` isolation.
- [x] **T2: Prepare one committed effective treatment per activation** — COMPLETED. Added fenced CAS `settle_pending_experiment`, `PreparedActivationAgent` carrier shared across service reconciliation and session execution, stop-and-await control listener cleanup on pre-turn store failures, durable `SessionTurn` setup errors, variant-before-caller composition, and runtime telemetry preservation.
- [x] **T3: Inherit cohort only at trusted new-child creation** — COMPLETED. Derived parent exclusively from authenticated `ToolInvocationContext`, moved generated child initialization behind reservation create-only branch, added explicit-ID experiment-only inheritance, enforced `verify_creation_claim` across race/failure-recheck winners, and verified 420/420 combined timing stress iterations.
- [x] **T4: Verify public visibility, export traces and document operation** — COMPLETED. Verified public HTTP/metadata/load projections expose `_experiment`, exported `harnx.experiment.{label,arm,applied}` on turn and request/attempt/helper spans, and documented usage, privacy/retention, rollout, mixed-version quota caveats, and recovery.

## Decisions and learnings

- **Storage namespace collision avoidance:** Early proposals to use custom property `experiment` or reserved extension `dev.harnx.experiment` were rejected after verification showed both were already publicly writable. Placing `_experiment` inside the already-protected `dev.harnx.session_properties` extension outside `PROPERTY_DEFINITIONS` keeps it unforgeable (underscore-prefixed names are rejected by `writable_name`/`is_custom_name`), tolerated by old readers, preserved by old property writers, and exposed automatically in existing metadata projections without adding a new top-level schema field. Mixed-version caveat: old writers count `_experiment` toward their 32-custom-property quota, so creation writers and workers should upgrade before enabling declarations.
- **Serde validation edge cases:** Serde's internally tagged unit variants (`Pending`, `None`) ignore extra fields even with `deny_unknown_fields`, and `serde_yaml` coerces numeric labels into strings. Custom deserialization for `ExperimentState` (private empty-struct variants) and explicit JSON string checks for `label` close both gaps.
- **Once-per-activation consistency and cleanup ordering:** Tool server demand previously reread metadata and built a scratch config independently from `prepare_session_runtime`. Threading a single `PreparedActivationAgent` eliminates mid-activation split treatment. Post-`prepare_activation_control` store failures must abort and await `PreparedControl` before releasing the lease and failing the activation so control requests stop before lease handoff.
- **Live lease ownership and residual:** `PatchGuard` compares only metadata's `worker_fence_token`, which lease acquisition does not advance. Passing live `NatsSessionLease` into `settle_pending_experiment` and `patch_guarded_if_changed_checked` revalidates broker lease ownership immediately before initial writes and outer `WrongLastRevision` retries. Residual accepted for follow-up: inside `harnx_nats_common::cas::update`, fresh transport-recovery resends after `TimedOut`/`Other` with unchanged metadata revision do not re-run the ownership callback (documented in `docs/nats/failover.md` and `docs/nats/recovery.md`; not cross-bucket atomic).
- **Create-only child admission and recovery:** Lazy `SessionInitializer` callbacks on `NatsSession::new_with_resolved_options_initializer` and `reserve_invocation_session_id_with_initializer` ensure existing sessions and same-invocation retries never read parent metadata, while `verify_creation_claim` runs before activity repair or creation-capable transcript open (including winners recovered after metadata-create errors).
- **Test and broker learnings:** `nats-server` v2.11.6 (`NATS_SERVER_BIN` and `PATH`) is required for broker-backed tests; `async-nats` socket flush does not guarantee broker `SUB` processing across separate connections, so control-liveness probes poll for acknowledgement. Final code/doc pre-submit passed build/fmt/Clippy/quality (`0` added/worsened, `6` resolved) and changeset checks; affected suite passed `10,101/10,103` with two unrelated `registry_ttl` `lost_cas_ack` timeouts passing `2/2` on serial rerun, followed by a clean 5-file docs reconciliation commit and conflict-free rebase onto `origin/main`.
