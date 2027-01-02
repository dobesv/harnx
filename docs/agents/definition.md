# Agent files and variables

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Define an agent, its variables, prompt body, and RAG documents.

## What is an Agent?

An agent is a Markdown file that combines a system prompt with model configuration, tools, variables, documents, and hooks. Agents are the core building block for tailoring Harnx to your workflow.

Each agent lives at:

```
<harnx-config-dir>/agents/<name>.md
```

An agent can also have a companion data directory at `<harnx-config-dir>/agents/<name>/` for storing related files (like variable source files or documents).

## Agent File Format

An agent file has two parts: YAML front-matter (configuration) and a Markdown body (the system prompt).

The front-matter starts at the first byte of the file with `---` and ends at the next line made up only of `---`. That line can't be indented; extra hyphens and trailing whitespace are fine. A `---` inside a value or comment doesn't end it. Without a closing line, Harnx reads the whole file as the prompt.

Here's a complete example showing all available front-matter fields:

```markdown
---
model: openai:gpt-6.2-sol
temperature: 0
top_p: 0.9
use_tools:
  - fs_*
  - bash_exec
description: A helpful coding assistant
version: "1.0"
instructions: null

variables:
  - name: project_dir
    description: The project directory
    default: "."
  - name: conventions
    description: Project coding conventions
    path: conventions.md

conversation_starters:
  - What can you help me with?
  - Let's debug this issue

documents:
  - docs/architecture.md
  - docs/api-reference.md

hooks:
  max_resume: 3
  Stop:
    - name: keep-going
      bash: resume "finish the checklist first"
---

You are a helpful coding assistant working on the {{project_dir}} project.

Follow these conventions:
{{conventions}}

The current OS is {{__os__}} and the shell is {{__shell__}}.
```

## Front-matter Fields Reference

| Field | Type | Default | Description |
|---|---|---|---|
| `model` | `string` | global default | LLM model ID (e.g. `openai:gpt-6.2-sol`, `claude:claude-sonnet-5-6`). If omitted, uses the globally configured model. |
| `role` | `string` | `assistant` | Agent purpose: `assistant` (interactive agent shown in menus), `subagent` (internal agent invoked via delegation), or `compaction` (session compaction agent). |
| `temperature` | `float` | global default | Controls randomness (0 = deterministic, 1 = creative). Inherited from global config when `model` is omitted. |
| `top_p` | `float` | global default | Nucleus sampling parameter. Alternative to temperature. Inherited from global config when `model` is omitted. |
| `use_tools` | `list` | none | YAML list of tool specifiers. Also accepts a comma-separated string for backward compatibility. See [Tools](tools.md#tools). |
| `bash_tools` | `list` | none | Tool specifiers exposed to script mode via a synthesized `bash` tool. See [Script Mode Tools](tools.md#script-mode-tools-bash_tools). |
| `description` | `string` | `""` | Short description shown in agent listings. |
| `version` | `string` | `""` | Version identifier for the agent. |
| `variables` | `list` | `[]` | Variables prompted on first use. See [Variables](#variables). |
| `conversation_starters` | `list` | `[]` | Suggested prompts shown when starting the agent in TUI mode. |
| `documents` | `list` | `[]` | Document paths for RAG integration. See [Documents](#documents-rag). |
| `instructions` | `string` | none | If set, overrides the Markdown body as the system prompt. |
| `compress_threshold` | `integer` | global `compress_threshold` | Context size, in tokens, at which this agent's sessions compact. A session override wins over it, and the model's input limit still caps it at 90%. Raise it for agents that need many files in view at once, such as researchers on a model with a 1M-token window. See [compression](../faq.md). |
| `compact_notice_tokens` | `integer` | none (off) | Soft context-size threshold, in tokens. Each time the request context crosses a new multiple of it (for `180000`: 180K, 360K, 540K), the runtime adds a `[Runtime note]` that reports the context size and suggests compacting at the next natural boundary. Unset or `0` turns the notes off. It's independent of `compress_threshold`, which still compacts at the hard threshold, and it has no global, environment or session override. |
| `max_compactions_without_input` | `integer` | global `max_compactions_without_input` | Stops a turn after this many compactions with no new input from outside the turn. The agent's value wins over the global one, including `0`, and unset or `0` means no limit. The shipped agents that set a compaction limit use `50` for orchestrators `atlas`, `sisyphus` and `daedalus`; `30` for long-running implementers `iris`, `hephaestus`, `plato` and `coder`; and `20` for the rest. See [Compaction limit](../configuration/behavior.md#compaction-limit) for what counts, when it's checked and how to resume. |
| `patches` | `string` or `list` | none | jaq filters that rewrite the agent config at session activation with caller principals bound as `$user`. See [Agent Patches (`patches`)](patches.md#agent-patches-patches). |
| `experiment` | `object` | none | Named baseline/variant A/B experiment (`label` and `patches`). See [Agent A/B experiments (`experiment`)](experiments.md). |
| `middleware` | `list` | `[]` | In-process tool-call scripts, including durable confirmations. See [Tool middleware and confirmation](hooks-and-middleware.md#tool-middleware-and-confirmation). |
| `hooks` | `object` | none | Per-agent lifecycle event hooks. See [Hooks](hooks-and-middleware.md#hooks). |

## Variables

Variables make agents reusable by injecting dynamic values into the system prompt. They're defined in the `variables` front-matter field.

### Variable Fields

| Field | Type | Required | Description |
|---|---|---|---|
| `name` | `string` | yes | Variable name. Used as `{{name}}` in the prompt. |
| `description` | `string` | yes | Shown to the user when prompting for a value. |
| `default` | `string` | no | Default value if the user doesn't provide one. |
| `path` | `string` | no | Path to a file whose contents become the variable's value. |

### How Variables are Resolved

When an agent starts, each variable's value is determined in this order:

1. **CLI argument** — passed via `--agent-variable name=value`
2. **File content** — if `path` is set, the file is read and its content becomes the value
3. **Default** — the `default` field value
4. **User prompt** — if none of the above provide a value, the user is prompted interactively

### File-sourced Variables

The `path` field lets you load a variable's value from a file. The path is resolved relative to the agent file's parent directory (`<config-dir>/agents/`).

```yaml
variables:
  - name: conventions
    description: Project coding conventions
    path: my-agent/conventions.md
```

This reads `<config-dir>/agents/my-agent/conventions.md` and uses its content as the variable value.

Constraints:
- The path must be relative (no absolute paths)
- Directory traversal with `..` is not allowed
- If both `path` and `default` are set, `path` takes priority (a warning is logged)

### Using Variables in Prompts

Reference variables with double-brace syntax:

```markdown
You are an expert {{language}} developer. Write clean, idiomatic {{language}} code.
```

Variables are interpolated in the system prompt (or `instructions` if set) before it's sent to the LLM.

## Built-in Variables

Harnx provides built-in variables that are always available, without needing to declare them. They use double-underscore naming:

| Variable | Description | Example Value |
|---|---|---|
| `{{__os__}}` | Operating system name | `linux`, `macos`, `windows` |
| `{{__os_distro__}}` | OS distribution details | `Ubuntu 22.04 (linux)`, `macOS 14.0` |
| `{{__os_family__}}` | OS family | `unix`, `windows` |
| `{{__arch__}}` | CPU architecture | `x86_64`, `aarch64` |
| `{{__shell__}}` | Current shell | `bash`, `zsh`, `powershell` |
| `{{__locale__}}` | System locale | `en-US`, `ja-JP` |
| `{{__now__}}` | Current date and time | `2025-01-15 14:30:00` |
| `{{__cwd__}}` | Current working directory | `/home/user/project` |
| `{{__user__}}` | Caller principals snapshot | `{user_id: "alice", users: ["alice"], groups: ["developers"], roles: ["admin"]}` |

Built-in variables are interpolated after custom variables, so they work everywhere custom variables do. Agent and session variables cannot override `__user__`. See [Dynamic Variables in Prompts](usage.md#dynamic-variables-in-prompts) for conditional prompt examples with `__user__`.

## Prompt Body

The Markdown body below the front-matter `---` fence is the agent's system prompt. It's sent as a `system` role message to the LLM, with the user's input sent separately as a `user` message.

```markdown
---
model: openai:gpt-6.2-sol
---
You are a helpful assistant that explains things clearly and concisely.
```

Running `harnx prompt -a my-agent "What is Rust?"` produces these messages:

```json
[
  {"role": "system", "content": "You are a helpful assistant that explains things clearly and concisely."},
  {"role": "user", "content": "What is Rust?"}
]
```

If the body is empty, no system message is generated and only the user message is sent.

The `instructions` front-matter field, if set, overrides the body entirely. This is useful when you want to set the prompt programmatically or keep the body as documentation while using a different prompt at runtime.

Both the body and `instructions` support `{{variable}}` and `{{__builtin__}}` interpolation.

## Documents (RAG)

The `documents` field lists files or URLs to include as retrieval-augmented generation (RAG) context. When an agent with documents starts, Harnx offers to initialize a RAG index.

```yaml
documents:
  - docs/architecture.md
  - docs/api-reference.md
  - https://example.com/guide.html
```

Relative paths are resolved from the agent's data directory.
