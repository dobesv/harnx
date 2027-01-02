# Agent patches and caller tailoring

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Tailor agent configuration using trusted caller principals.

## Agent Patches (`patches`)

The `patches` front-matter field lets an agent rewrite its own configuration at session activation based on the caller who created the session. For example, an agent can offer developer tools to engineering staff while presenting a restricted tool set to others.

### Configuration

`patches` accepts a single jaq filter string or a YAML list of jaq filter strings:

```yaml
patches:
  - 'if ($user.groups | index("developers")) then . else .use_tools |= map(select(. != "coder" and . != "fs")) end'
```

### How Patches Run

- **Input**: The filter receives the agent's serialized configuration as a JSON object (including `use_tools`, `bash_tools`, `skills`, `instructions`, `model`, and other front-matter fields).
- **Bound variable (`$user`)**: The session creator's caller principals are bound to `$user` as a JSON object with four keys:
  - `user_id`: The raw resolved user identity string, or `null`.
  - `users`: List of expanded user identities from `users.yaml` aliases (includes `user_id`), or empty.
  - `groups`: List of group memberships resolved from request headers and `users.yaml`, or empty.
  - `roles`: List of role memberships resolved from request headers and `users.yaml`, or empty.
- **Evaluation timing**: The worker prepares the effective agent once per session activation (after settling any pending [experiment](experiments.md) assignment) and shares that snapshot between tool-server startup and turn execution.
- **Evaluation order**:
  1. Base agent configuration (including package patches)
  2. Persisted session overrides (such as `.set use_tools`)
  3. Matching [`experiment.patches`](experiments.md#composition-validation-and-failures) (when the session is assigned `variant` for the agent's current `experiment.label`)
  4. Agent `patches` (with `$user` bound)
  5. Runtime resolution (re-resolving the model if `model` changed, re-validating middleware, reading the listed `skills`, server selection, and run limits)

Because `patches` runs after session overrides, a session override cannot re-add tools that the patch removes. But removing tools by name does not block `*` or glob selectors (such as `fs_*`) in `use_tools`, `bash_tools` or a skill's `use_tools`. A branch that needs a real restriction must set explicit allowlists without wildcards, and keep only skills whose `use_tools` have none either.

Removing an entry from `skills` removes the skill's text and the tools only it provides. Skills are read after the patches run, so a removed skill is never opened and can't fail the session.

### Invariants and Runtime State

- **State preservation**: Serde-skipped runtime state (agent-owned tools, shared and session variables, resolved model when the model ID is unchanged, middleware package origin, hook package directories, and the stamped principal snapshot) is preserved across the patch round-trip. If a patch changes the `model` ID, the worker re-resolves the new model from its client catalog.
- **Base agent immutable**: The baseline agent definition in memory and on disk is never modified. Each activation derives its effective configuration fresh from the baseline agent and that session's stored snapshot.
- **Single object output**: Each filter must produce exactly one JSON object. Empty output, multiple outputs, or non-object output are errors.
- **Immutable fields**: A caller patch must not modify the agent `name` or `experiment` declaration. (`experiment.patches` also cannot change `name`, `experiment`, or caller `patches`.)

### Validation and Fail-Closed Behavior

Harnx compiles and validates `patches` filters at agent load time, catching syntax errors and references to undeclared variables before a session runs.

At session activation, patch execution fails closed:
- Compilation or runtime filter errors
- Empty or multiple filter outputs
- Non-object output
- Modifying the agent `name` or `experiment` declaration
- Output that fails AgentConfig deserialization

Any of these conditions terminates the activation with an error naming the agent and filter. On upgraded workers, the session never falls back to the unpatched (more permissive) configuration.

### Filter Termination and Determinism

- **Filter termination**: jaq filters run synchronously on worker threads without a timeout or step limit. Filters must terminate; a non-terminating filter (such as `repeat(1) | select(false)`) will hang worker activation indefinitely.
- **Determinism across activations**: Each worker activation evaluates `patches` once and shares the resulting effective config between tool-server startup and turn execution. Still avoid non-deterministic jaq built-ins such as `now` or `env` so re-activations and restarts produce consistent settings.
- **Diagnostics and sensitive data**: When a patch produces invalid configuration or fails to deserialize, error diagnostics log the failing fields. Avoid copying sensitive `$user` values into configuration fields that could fail validation or be exposed in error sinks.

### Example: Role-Based Tool Tailoring

This agent gives coding tools and delegation instructions only to callers in the `developers` group:

```markdown
---
model: openai:gpt-6.2-sol
use_tools:
  - jira
  - confluence
  - coder
  - fs
bash_tools:
  - jira
  - fs
skills:
  - name: triage
  - name: coding
patches:
  - |
    if ($user.groups | index("developers")) then . else
      .use_tools = ["jira", "confluence"]
      | .bash_tools = ["jira"]
      | .skills = [{"name": "triage"}]
    end
---
You are a Jira assistant.
{% if "developers" in __user__.groups %}You may delegate coding work to coder.{% endif %}
```

- When a caller in the `developers` group starts a session, the filter changes nothing. The model receives all four tools, can use `jira` and `fs` in script mode, and gets both skills with the tools they select. The prompt includes the delegation instruction.
- When a caller outside `developers` starts a session, the filter keeps only the `jira` and `confluence` tools, `jira` in script mode, and the `triage` skill with the tools it selects. The prompt omits the delegation instruction. All three lists need the restriction, since a tool left out of `use_tools` can still come from `bash_tools` or a skill.
- For local CLI and TUI sessions, `__user__.groups` is empty, so the prompt renders the non-developer branch. But local sessions do not run `patches`, so the agent keeps its full declared tools and skills. Only NATS worker sessions apply `patches`.

### Where Caller Principals Come From

- **HTTP (`harnx-serve`)**: Resolved from configured identity headers/cookies (`serve_user_id_sources`), group headers (`serve_group_headers`), and role headers (`serve_role_headers`), merged with alias identities and configured groups/roles from `users.yaml`.
- **A2A (`harnx-a2a-server`)**: Resolved from `--user-id-header`, `--group-header`, and `--role-header`, merged with `users.yaml`. The snapshot is stored with the initial message reservation and retained during crash recovery.
- **CLI / TUI / ACP**: Local sessions run without request membership headers. They receive `user_id`-only or anonymous principals (`user_id: null`, empty lists).
- **Legacy sessions**: Sessions created before principal snapshots were introduced fall back to `user_id`-only principals (or anonymous).

### Caveats and Boundaries

- **Fixed at creation**: Caller principals are captured once when the session is created. If another user prompts an existing session, the session retains the creator's tailoring.
- **Membership changes**: Updates to group or role memberships apply to new sessions only.
- **Inheritance**: Sub-agents (`*_session_new`, `*_session_prompt`, `*_session_send`) and handoffs inherit the parent session's caller-principals snapshot verbatim. (For experiment cohorts, only sub-agents inherit at creation; handoffs do not — see [Sub-Agent Inheritance and Agent Handoffs](experiments.md#sub-agent-inheritance-and-agent-handoffs).)
- **Not an access-control boundary**: `use_tools`, `bash_tools` and `skills` select tools independently. Removing a tool from `use_tools` does not remove it from script mode (`bash_tools`) or from a skill that lists it; a patch must update all three. Model tool dispatch rejects names outside the tool set declared for that completion, before running tool middleware or providers, including undeclared aliases. Resumed HITL rounds without a completion snapshot resolve the current input agent's tool selection. This does not replace resource-level authorization: script helpers and explicit operator calls have their own permissions, and replay can recover results of already-accepted calls.
- **Authorization uses live memberships**: Access control (`access.yaml` rules and A2A context owner bindings) continues to evaluate live request memberships on every call, never the session's customization snapshot.

### Rolling Upgrades and Fleet Deployment

When deploying `patches` across an existing cluster:

1. **Upgrade workers first**: Older worker binaries do not recognize the `patches` front-matter field and run the unpatched, more permissive configuration. They also treat `user_principals` as an unknown custom property rather than a read-only system property.
2. **Upgrade servers and frontends**: Update `harnx-serve`, `harnx-a2a-server`, and other property-writing replicas so they capture caller principals at session creation. Sessions created by replicas that were not upgraded have no principal snapshot and keep the `user_id`-only fallback after rollout. Recreate those sessions once every property-writing replica is upgraded to get membership-based tailoring.
3. **Enable `patches` and widen access last**: Add `patches` to agent definitions and grant broader access only after all cluster workers run the new release.
4. **Rollback sequence**: If rolling back, remove or revert `patches` from agent definitions before rolling back workers.
