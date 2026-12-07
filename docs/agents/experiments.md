# Agent A/B experiments (`experiment`)

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Run a named baseline/variant A/B trial on an agent's model, tools, prompts, or other patchable settings with sticky per-session cohorts, sub-agent inheritance, and OpenTelemetry visibility.

## Configuration

Add an optional `experiment` block to an agent's YAML front matter:

```yaml
experiment:
  label: prompt-v2
  patches:
    - '.model = "claude:claude-sonnet-5-5"'
    - '.instructions = "Review diffs for correctness first, then style."'
```

- **`label`** (required, non-blank string): Identifies the trial across agents. One label defines one group experiment; editing `patches` under the same `label` updates the variant for sessions already in that trial rather than starting a new one. Use a new `label` when you want a separate trial for new sessions. Use non-sensitive names only (no PII or secrets) — see the [experiment label privacy and trace retention warning](../tracing.md#experiment-attributes).
- **`patches`** (required, string or list of strings): One jaq filter string or a YAML list of jaq filter strings, using the same syntax and `$user` caller-principals variable as [agent `patches`](patches.md#agent-patches-patches).

### Runnable Example

Save an agent at `~/.config/harnx/agents/reviewer.md`:

```markdown
---
model: openai:gpt-6.2-sol
use_tools:
  - fs_read
  - fs_grep
  - harnx_read_session_meta
experiment:
  label: prompt-v2
  patches:
    - '.instructions = "Variant: verify edge cases and error paths before summarizing."'
---
Baseline: summarize the code review findings clearly and concisely.
```

Run a session through a NATS worker (local or remote cluster) and inspect its assigned cohort:

```sh
harnx --agent reviewer --session ab-trial-1 prompt "Review src/main.rs"
harnx info session reviewer ab-trial-1 --format json
```

In the JSON output, `extensions["dev.harnx.session_properties"]["_experiment"]` shows the committed assignment (`baseline` or `variant`) for `prompt-v2`.

## Enrollment and Sticky Lifecycle

- **New root sessions start `pending`**: Upgraded creation writers record `_experiment` as `{"state": "pending"}` (`inherit: false`) in the session's first metadata record (revision 1). Created-but-unactivated sessions remain `pending` until a worker activates them.
- **First-activation 50/50 enrollment**: On a `pending` session's first worker activation, the worker loads the baseline agent definition first. If the baseline agent declares `experiment`, the worker samples `baseline` or `variant` with equal 50/50 probability and settles `_experiment` with a fenced compare-and-swap before starting tool servers or running the turn.
- **No declaration (`none`) and legacy sessions**: If the baseline agent loads without an `experiment` field, `pending` settles to terminal `none`. Sessions created before experiments existed have no `_experiment` key and are legacy. Neither `none` nor legacy sessions enroll automatically if you add `experiment` later.
- **Failure before vs. after enrollment**: If loading the baseline agent fails before enrollment, `pending` stays untouched and the activation records a durable setup error instead of permanently settling to `none`. If enrollment commits and configuration setup then fails, the committed `label` and `arm` stay pinned.
- **Sticky label and arm**: Once settled to `assigned`, a session keeps its original `label` and `arm` across turns, resumes, and worker restarts.
- **Removing or changing `label`**: If you remove `experiment` from the agent or change its `label`, already-assigned sessions keep their stored `label` and `arm` and run the ordinary baseline configuration on subsequent activations. If you later restore the original `label`, `variant` sessions resume applying that label's currently configured `experiment.patches`.
- **Operator calls on `pending` sessions**: Operator inspection/tool calls run caller `patches` only and do not enroll a `pending` session.

## Composition, Validation, and Failures

The worker prepares one effective configuration per claimed activation (after settling `pending` if needed), derives tool-server demand from that snapshot, and passes the same prepared configuration to turn execution. Editing the agent file mid-turn takes effect on the next activation rather than splitting tool startup from turn execution.

Fields are composed in this order:

1. Baseline agent definition (including package patches)
2. Persisted session overrides (such as `.set use_tools`)
3. `experiment.patches` (only when the session is assigned `arm: "variant"` and the agent's current `experiment.label` matches the session's assigned `label`)
4. Caller [`patches`](patches.md#agent-patches-patches) (with `$user` bound)
5. Runtime resolution (package-relative model/fallback resolution, variable resolution, middleware validation, and required-model checks)

Invariants and failure handling:

- **Immutable fields**: `experiment.patches` cannot change `name`, `experiment`, or caller `patches`; caller `patches` cannot change `name` or `experiment`. Each filter must output a single JSON object.
- **Caller tailoring runs last**: Caller `patches` run after `experiment.patches` and may replace values set by the variant before final validation runs.
- **No silent baseline fallback**: Syntax and `$user` references are validated at agent load time. At activation, jaq runtime errors, non-object outputs, immutable-field edits, invalid deserialized configs, or an invalid final primary model or middleware config fail the turn with a durable execution error — Harnx never falls back to baseline. Unknown fallback model IDs retain existing warn-and-skip behavior.
- **Enrollment store failures**: If reading metadata or committing `pending` settlement fails before turn execution, the worker stops and joins the activation's control listener before releasing its lease and failing the activation.

## Sub-Agent Inheritance and Agent Handoffs

### Sub-Agents (`session_new`, `session_prompt`, `session_send`)

- **Inherited at creation**: New child sessions created via `{agent}_session_new`, `{agent}_session_prompt`, or `{agent}_session_send` copy their trusted parent's assigned `label` and `arm` into their initial metadata record (revision 1, `inherit: true`). If the parent is legacy, `pending`, or `none`, the child starts as terminal `none` — children never enroll independently. If reading the parent fails or parent state is malformed, new-child creation fails instead of picking a cohort.
- **Matching-label rule**: A child applies its own `experiment.patches` only when its inherited `arm` is `"variant"` and its own agent definition declares the exact same `label`. Otherwise it runs ordinary configuration while keeping the inherited assignment, so grandchildren whose agent declares that `label` still inherit and apply it.
- **Existing children and retries**: Resuming an existing child or replaying a creation retry keeps the child's existing state without re-reading the parent. Hidden parent arguments that disagree with trusted invocation context are rejected and cannot select a cohort.

### Agent Handoffs (`{agent}_session_handoff`)

Handoffs do **not** propagate experiment cohorts. A new handoff target starts as an ordinary `pending` root session and enrolls independently for the destination agent's `experiment` declaration on its first activation; an existing target keeps its existing state.

## Inspecting Assignments and Telemetry

### Protected Internal Property (`_experiment`)

Harnx stores experiment state under the internal key `_experiment` inside `dev.harnx.session_properties`, outside `PROPERTY_DEFINITIONS` and outside the public custom-property name grammar.

```json
{"value": {"state": "pending"}, "inherit": false}
{"value": {"state": "none"}, "inherit": false}
{"value": {"state": "assigned", "label": "prompt-v2", "arm": "baseline"}, "inherit": true}
{"value": {"state": "assigned", "label": "prompt-v2", "arm": "variant"}, "inherit": true}
```

- **Not publicly writable**: `harnx_write_session_meta`, sub-agent `metadata.properties`, inheritance toggles, and raw extension writes cannot create, change, clear, or forge `_experiment`.
- **User data stays separate**: Public custom `properties.experiment` text and arbitrary `dev.harnx.experiment` extension entries remain user-owned data; Harnx leaves them untouched and never treats them as enrollment state.

### Public Projections

No new top-level metadata schema field is added. `_experiment` appears in existing property projections:

- **`harnx_read_session_meta`**: Returned under `properties._experiment`.
- **`session_load`**: Returned under `metadata.properties._experiment` when it fits the `min(4096 bytes, read.max_output_bytes / 4)` metadata allowance. A larger `read.max_output_bytes` helps only when the budget is below 16384 bytes, so its quarter is under the 4096-byte cap; the default 131072-byte budget already reaches the cap. If properties are still truncated, read `_experiment` through `harnx_read_session_meta` or `harnx info session --format json` instead.
- **HTTP redacted metadata and `harnx info session --format json`**: Returned under `extensions["dev.harnx.session_properties"]["_experiment"]`.

### OpenTelemetry Attributes

Assigned sessions export three attributes on `invoke_agent {agent}`, `llm_call`, and every `chat {model}` attempt span (including retries, fallbacks, and `title` or `compaction` helper calls, while preserving each helper request's own `harnx.agent.name` and `harnx.llm.call.purpose` identity):

| Attribute | Value | Notes |
| --- | --- | --- |
| `harnx.experiment.label` | Assigned label string | Present whenever `_experiment` is `assigned` |
| `harnx.experiment.arm` | `"baseline"` or `"variant"` | Present whenever `_experiment` is `assigned` |
| `harnx.experiment.applied` | `true` or `false` | `true` only when matching variant `experiment.patches` ran; `false` for `baseline` and when the declaration was removed or its `label` changed |

Sessions in `pending`, `none`, or legacy state omit all three `harnx.experiment.*` attributes. See [OpenTelemetry Tracing](../tracing.md#experiment-attributes) for span structure, label privacy and trace retention warnings, and collector setup.

## Rollout, Mixed-Version Quota Caveat, and Recovery

- **Upgrade order**: Upgrade all session-creation writers (`harnx-serve`, `harnx-a2a-server`, frontends) and workers **before** adding `experiment` to agent definitions.
- **Older workers**: Workers without experiment support preserve `_experiment` as an unknown extension entry, ignore `experiment` in agent front matter, run ordinary baseline configuration, and emit no `harnx.experiment.*` span attributes.
- **Mixed-version custom-property quota caveat**: Upgraded writers exclude `_experiment` from the 32-custom-property limit (`CUSTOM_PROPERTIES_MAX`). Older property writers (`harnx-serve`, `harnx-a2a-server`, or older workers executing `harnx_write_session_meta`) count any unknown key in `dev.harnx.session_properties`—including `_experiment`—as one custom property against that 32-property ceiling. Upgrade all property writers before filling custom properties near 32 on new sessions.
- **Property byte budget**: `_experiment` lives inside `dev.harnx.session_properties`, so it counts toward that namespace's 64 KiB cap (`EXTENSION_NAMESPACE_MAX_BYTES`). Every reader, including older workers, rejects a record whose namespace exceeds the cap, so experiment state can't get a separate allowance on top of it. Terminal `none` adds about 60 bytes and `assigned` adds about 90 bytes plus the label's length. A parent whose inheritable properties already fill the namespace to within that margin makes generated child creation fail with `extension namespace 'dev.harnx.session_properties' exceeds 65536 bytes`. Keep inheritable custom properties well below the cap on sessions that create children.
- **Rolling back workers**: An older worker's generic property inheritance copies any `inherit: true` entry, including an assigned `_experiment`, when it creates a child through `{agent}_session_new`, `{agent}_session_prompt`, or `{agent}_session_send`. The copied entry is the same `{"state": "assigned", "label", "arm"}` value with `inherit: true` that trusted inheritance writes for those tools, so after re-upgrade such children read as members of the parent's cohort, exactly as if an upgraded worker had created them. `pending` and `none` are stored with `inherit: false`, so older workers never copy them, and their children start as legacy sessions that never enroll. If you need children created during a rollback window to stay out of a trial, stop creating children from assigned sessions until workers are upgraded again.
- **Stopping an experiment**: Remove `experiment` from the agent definition (or change its `label`). Sessions stop applying the variant on their next activation while preserving their original cohort.
- **Recovering from an invalid variant**: If an `experiment` patch produces invalid configuration and fails activations, fix `experiment.patches` or remove the `experiment` block in the agent file; the next activation recovers and keeps the session's committed cohort.
