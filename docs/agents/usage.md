# Using agents and examples

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Run agents, hand off work, and copy complete examples.

## Using Agents

### From the Command Line

```sh
harnx --agent <name>                    # Start an agent
harnx prompt --agent <name> "your question" # Run a non-interactive prompt
harnx --list-agents                     # List available agents
```

You can also pass variable values directly:

```sh
harnx prompt --agent coder --agent-variable language rust "write a web server"
```

### From the TUI

```
.agent <name>        Switch to an agent
.info agent [<name>] Show fully-rendered agent config (interpolated)
.edit agent          Edit the agent's .md file
.save agent [name]   Save current agent configuration
```

### Inline Prompt

Use `--prompt` to create a temporary agent without a file:

```sh
harnx prompt --prompt "You are a helpful translator" "translate hello to French"
```

## Agent Handoffs

An agent can permanently transfer a conversation to another assistant with a
synthetic `{agent}_session_handoff` tool. A handoff is different from nested
delegation: the source turn finishes immediately after the target prompt is
durably queued, and the target runs as an ordinary top-level NATS session. The
source does not wait for the target's response.

The optional `session_id` follows the same rules as `{agent}_session_prompt`:

- Omit it, or pass an empty/whitespace value, to generate a new target session.
- Pass an unused ID to create that exact target session.
- Pass an existing session owned by the target agent to continue its transcript.
- IDs are local to the target agent: another agent can use the same ID independently.
  For example, two review agents can each use `review-12345` without sharing history.

Do not invent an ID when a generated session is desired. When omitted, the
tool reserves the new target session ID during tool execution and dispatches
to that same ID. The tool result carries the target agent and child session ID
(text `"Handing off to <agent>; target session: <id>."` and a structured
`handoff: {agent, session_id}` marker without a user-only audience restriction),
making the target identity visible in both parent model context and session
dumps. Web and TUI interfaces render a static navigable row pointing to the
child session. The committed target ID is confirmed after the prompt is
persisted and worker activation is published. Bare and package-qualified
targets stay on the current cluster; explicit `agent@cluster` targets use that
configured cluster.

The source session keeps its agent configuration, history, hooks, persistence
backend, and lease. The target's normal activation independently loads its
metadata, acquires its lease, reconciles its hooks, and drains the queued turn.
Handoffs do not inherit the source session's experiment cohort: a new target
starts as an ordinary `pending` root session and enrolls independently for the
target agent's `experiment` declaration, while an existing target keeps its
existing state (see [Sub-Agent Inheritance and Agent Handoffs](experiments.md#sub-agent-inheritance-and-agent-handoffs)).
Web and TUI clients follow the confirmed target; one-shot CLI output reports the
handoff without automatically following it.

<a id="examples-1"></a>

## Examples

### Simple Assistant

A minimal agent at `<config-dir>/agents/grammar-genie.md`:

```markdown
---
model: openai:gpt-6.2-sol
temperature: 0
---
Your task is to take the text provided and rewrite it into a clear,
grammatically correct version while preserving the original meaning
as closely as possible. Correct any spelling mistakes, punctuation errors,
verb tense issues, word choice problems, and other grammatical mistakes.
```

### Code Assistant with Tools

An agent with access to filesystem and shell tools:

```markdown
---
model: claude:claude-sonnet-5-5
use_tools:
  - fs_*
  - bash_exec
  - bash_spawn
  - bash_wait
  - bash_terminate
description: Coding assistant with file and shell access
---
You are an expert software engineer. You can read and write files,
and run shell commands to help the user with coding tasks.

The user is working on {{__os__}} ({{__arch__}}) with {{__shell__}}.
Their current directory is {{__cwd__}}.
```

### Agent with File-sourced Variables

An agent that loads project conventions from a file:

```markdown
---
variables:
  - name: project
    description: Project name
    default: my-project
  - name: conventions
    description: Coding conventions
    path: code-assistant/conventions.md
---
You are a coding assistant for the {{project}} project.

Follow these conventions:
{{conventions}}
```

The file `<config-dir>/agents/code-assistant/conventions.md` is read at startup and its content replaces `{{conventions}}` in the prompt.

### Agent with Documents

An agent that uses RAG to answer questions from project docs:

```markdown
---
model: openai:gpt-6.2-sol
documents:
  - project-docs/architecture.md
  - project-docs/api-reference.md
  - project-docs/changelog.md
description: Project documentation assistant
---
You are a project assistant. Answer questions using the provided
documentation. If the docs don't cover something, say so clearly.
```


### Dynamic Variables in Prompts

Agent prompts are rendered using [MiniJinja](https://github.com/mitsuhiko/minijinja). In addition to the custom variables defined in front-matter, several dynamic variables are available:

- `{{ agent.model }}`: The active model ID (e.g., `openai:gpt-6.2-sol`). This updates automatically if the agent falls back to a different model.
- `{{ tools }}`: A list of available tools. You can iterate over them: `{% for t in tools %}- {{ t.name }}: {{ t.description }}{% endfor %}`.
- `{{ __os__ }}`, `{{ __arch__ }}`, `{{ __shell__ }}`, `{{ __cwd__ }}`, `{{ __now__ }}`, `{{ __locale__ }}`: Environment and system information.
- `__user__`: The session creator's caller-principals snapshot, with exactly four fields: `user_id`, `users` (expanded user aliases), `groups`, and `roles`. When a session has no stored snapshot but does have a `user_id` (such as a legacy session), Harnx returns user-id-only principals (`user_id` set, `users: [user_id]`, empty `groups` and `roles`). Only an anonymous session gets a null `user_id` (`none`) and empty lists. Agent and session variables cannot override `__user__`. The snapshot stays fixed for the session and is inherited by subagents and handoffs; it customizes prompts, not access checks. See [Agent Patches (`patches`)](patches.md#agent-patches-patches) for tool tailoring and caveats.

Use group membership to conditionally include instructions:

```jinja
{% if "developers" in __user__.groups %}You may delegate coding work to coder.{% endif %}
```

### Detecting Environment-Specific Tooling

Sometimes you need agent behavior to adapt based on which tools are available. For example, agents running in a Kubernetes sandbox have different filesystem and workflow constraints than agents running locally.

**Check `tools`, not `agent.use_tools`.** The `tools` variable contains resolved tool declarations—only tools that are actually registered and available. The `agent.use_tools` field lists declared tool names from front-matter, which may include tools that don't exist in the current environment. Checking `agent.use_tools` produces false positives when tools are declared but not registered.

**Detection idiom.** To check whether a specific tool is available:

```jinja
{% set has_sandbox = (tools | selectattr('name', 'equalto', 'sandbox_connect') | list | length) > 0 %}
{% if has_sandbox %}
{{sandbox_workflow}}
{% else %}
<local workflow instructions>
{% endif %}
```

**Single-pass rendering constraint.** File-backed variables (those with `path:` in front-matter) are substituted as literal strings without MiniJinja re-evaluation. Template tags (`{% if %}`, `{{ var }}`) inside fragment files are emitted verbatim, not evaluated. If you need conditional branching, place the `{% if %}` block in the agent body and keep fragments as pure Markdown.

**One workflow per branch (no silent fallback).** When branching on a tool server's resolved tools, have the configured-server branch describe only that server's tools, without fallback or failure-recovery instructions pointing back to an alternative toolset. Leaving fallback advice in the prompt blurs which workflow the model picks and hides a broken tool server instead of surfacing its error (for example, `packages/pantheon/agents/atlas.md` and `sisyphus.md` render `shared/review-feedback-reviews.md` when `reviews_link` is in `tools` and `shared/review-feedback-bash.md` otherwise).

**Workflow categories.** Pantheon agents use three patterns for sandbox-adaptive prompts:

| Category | When to use | Workflow fragment |
|----------|-------------|-------------------|
| **CREATE** | Orchestrators that create and own sandbox lifecycle | `shared/sandbox-workflow-create.md` |
| **INHERIT** | Workers delegated by an orchestrator (sandbox already bound) | `shared/sandbox-workflow-inherit.md` |
| **DUAL** | Research agents that may run standalone or delegated | `shared/sandbox-workflow-dual.md` |
