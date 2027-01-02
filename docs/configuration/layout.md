# Configuration layout and agent settings

[Documentation](../README.md) · [Configuration Guide](../configuration-guide.md)

Find configuration files and configure NATS connections or agent defaults.

## Configuration Directory

The configuration files are located in `<user-config-dir>/harnx/`. The exact location depends on your operating system:

| OS      | Path                                                    |
| ------- | ------------------------------------------------------- |
| Windows | `C:\Users\Alice\AppData\Roaming\harnx\`               |
| macOS   | `/Users/Alice/Library/Application Support/harnx/`     |
| Linux   | `/home/alice/.config/harnx/`                           |

To find the config directory on your system:

```sh
harnx --info | grep config_file
```

## Folder Structure

Harnx organizes configuration into the following structure:

```text
~/.config/harnx/
├── config.yaml          # Global settings
├── access.yaml          # Agent and session access control rules (optional)
├── users.yaml           # User identity aliases for access checks (optional)
├── clients/             # LLM provider configurations
│   ├── openai.yaml
│   └── claude.yaml
├── tool_servers/        # Tool servers (native toolsets and bridged MCP servers)
│   ├── fs.yaml
│   ├── bash.yaml
│   └── exa.yaml
├── agents/              # Agent definitions (.md files)
│   └── coder.md
└── skills/              # Instructions and tools that agents can share
    └── release/
        └── SKILL.md
```

## Main Configuration (`config.yaml`)

The `config.yaml` file contains global behavior and appearance settings.

### LLM

- **model**: Specify the default model to use (e.g., `openai:gpt-6.2-sol`).

### Behavior

- **stream**: Whether to use streaming for responses. (`true`/`false`)
- **keybindings**: Choose between `emacs` or `vi` style.
- **editor**: Command used to edit messages and configuration files. See [Choosing an editor](#choosing-an-editor).
- **wrap**: Text wrapping behavior (`no`, `auto`, or a number).
- **wrap_code**: Whether to wrap code blocks. (`true`/`false`)

#### Choosing an editor

Harnx uses the first of these that is set:

1. `HARNX_EDITOR`, or `editor` in `config.yaml`
2. `VISUAL`
3. `EDITOR`

The value is a command name or path, without arguments. If that command can't be
found, Harnx reports an error rather than opening a different editor.

When none is set, Harnx runs the first command it finds on `PATH`:

- Linux: `sensible-editor`, `editor`, then `nano`. On Debian and Ubuntu, the
  first two open the editor picked with `select-editor` or `update-alternatives`.
- macOS: `nano`
- Windows: `notepad`

### Tool Use

- **tool_use**: Set to `false` to disable all tool use globally.
- **use_tools**: Which tools to enable by default (`*` for all).
- **toolsets**: Group tools into named sets for easy assignment.
- **script_tools**: Define custom in-process script tools backed by Bash or Python. See the [Script Tools Guide](../script-tools.md).

## NATS Servers (`nats_servers/`)

Harnx supports high-availability distributed mode via NATS. Each cluster is defined in a file like `nats_servers/local.yaml`.

The **filename** (without `.yaml`) is used as the cluster key (e.g., `agent@local`).

```yaml
url: "nats://localhost:4222" # NATS server URL
token: "${NATS_TOKEN}"       # Optional auth token
# user: "harnx"              # Optional NATS user, for a broker that names its users
# password: "${NATS_PASSWORD}" # Goes with user
user_id: "cluster-owner"     # Optional default owner for new sessions on this cluster
tls: true                    # Enable TLS
tls_cert: "/path/to/cert"    # Optional client cert
tls_key: "/path/to/key"      # Optional client key
# tls_ca: "/path/to/ca"      # Optional CA (Note: not supported with client cert)
```

See the [NATS HA Guide](../nats-ha.md) for more details.

## Agents (`agents/`)

Agents are Markdown files with YAML front-matter in `<config-dir>/agents/<name>.md`. See the [Agent Guide](../agent-guide.md) for complete agent configuration, built-in variables, tools, and handoffs.

### Customizing Agents by Caller (`patches` and `__user__`)

Agents can adapt their tools and system prompts based on the caller who created the session:

- **`patches` front-matter field**: One jaq filter string or a YAML list of jaq filter strings that rewrites the agent's configuration at session activation, with the caller's principals bound as `$user`.
- **`__user__` prompt variable**: A dynamic variable in prompt templates containing the creator's principals (`user_id`, `users`, `groups`, `roles`).

#### `patches` Evaluation Semantics

- **Input**: The agent configuration serialized as JSON (`use_tools`, `bash_tools`, `skills`, `instructions`, `model`, etc.).
- **Bound variable (`$user`)**: JSON object containing:
  - `user_id`: Raw caller identity string or `null`.
  - `users`: Expanded user aliases from `users.yaml` (includes `user_id`), or empty.
  - `groups`: Resolved groups from headers and `users.yaml`, or empty.
  - `roles`: Resolved roles from headers and `users.yaml`, or empty.
- **Timing and frequency**: Evaluated once per session activation on the worker and shared between tool-server startup and turn execution. (See [Agent Patches](../agents/patches.md) and [Agent A/B Experiments](../agents/experiments.md).)
- **Evaluation order**:
  1. Base agent configuration (including package patches)
  2. Persisted session overrides (e.g. `.set use_tools`)
  3. Matching [`experiment.patches`](../agents/experiments.md#composition-validation-and-failures) (when assigned `variant` for the agent's current `experiment.label`)
  4. Agent `patches` (with `$user` bound)
  5. Runtime resolution (re-resolving the model if changed, middleware validation, reading the listed `skills`, server selection, and run limits)

Because `patches` runs after session overrides, overrides cannot re-add tools removed by a patch. But removing tools by name does not block `*` or glob selectors (such as `fs_*`) in `use_tools`, `bash_tools` or a skill's `use_tools`. A branch that needs a real restriction must set explicit allowlists without wildcards, and keep only skills whose `use_tools` have none either.

- **Invariants**: Serde-skipped runtime state (variables, agent-owned tools, unchanged model, middleware origin, hook package directories) is preserved. The baseline agent in memory and on disk is never modified.
- **Strict single output**: The filter must output exactly one JSON object. Empty, multiple, or non-object outputs fail activation.
- **Immutable fields**: A caller patch must not modify the agent `name` or `experiment` declaration. (`experiment.patches` also cannot change `name`, `experiment`, or caller `patches`.)
- **Fail closed**: Filter syntax is validated when the agent is loaded. At session activation, any compile error, runtime evaluation error, invalid output, immutable-field edit, or deserialization failure terminates the activation with an error naming the agent and filter. On upgraded workers, the session never runs unpatched.

#### Example

```yaml
use_tools: [jira, confluence, coder, fs]
patches:
  - 'if ($user.groups | index("developers")) then . else .use_tools |= map(select(. != "coder" and . != "fs")) end'
```

Callers with `groups: [developers]` retain all four tools. Callers without that group see only `jira` and `confluence`. This agent has no `bash_tools` or `skills`; if yours does, restrict those lists too, as in the [role-based tailoring example](../agents/patches.md#example-role-based-tool-tailoring).

#### Caveats and Boundaries

- **Fixed at creation**: Caller principals are captured once when the session is created. Subsequent callers prompting an existing session receive the creator's tailoring.
- **Membership changes**: Updates to group or role memberships take effect in new sessions only.
- **Inheritance**: Sub-agents and handoff sessions inherit the parent session's caller-principals snapshot verbatim. (For experiment cohorts, only sub-agents inherit at creation; handoffs do not — see [Sub-Agent Inheritance and Agent Handoffs](../agents/experiments.md#sub-agent-inheritance-and-agent-handoffs).)
- **Not an access-control boundary**: `use_tools`, `bash_tools` and `skills` select tools independently. Removing a tool from `use_tools` does not remove it from script mode (`bash_tools`) or from a skill that lists it; a patch must update all three. While model tool dispatch rejects undeclared names before middleware or providers run, script helpers and operator calls keep their own permissions, and `patches` does not replace resource-level authorization (see [Agent patches caveats](../agents/patches.md#caveats-and-boundaries) and [Agent tools](../agents/tools.md#tools)).
- **Authorization uses live memberships**: Access control (`access.yaml` and A2A owner binding) always evaluates live request memberships, never the session customization snapshot.
- **Rolling upgrade order**: Upgrade workers before `harnx-serve`, `harnx-a2a-server`, and other frontends. Deploy `patches` in agent definitions and expand user access last. Older workers do not recognize `patches` and run the unpatched configuration. Rollback requires removing `patches` before rolling back workers.
- **Filter termination and determinism**: Patches must terminate; jaq filters have no execution timeout. Each activation evaluates patches once and shares the prepared configuration between tool-server startup and turn execution; still avoid non-deterministic built-ins like `now` or `env` across restarts. Avoid copying `$user` fields into config values that could be rejected and logged in server error diagnostics.

## Example Configuration

A comprehensive reference for the new folder structure and common provider/server examples can be found in the repository at:

[**example_config/**](https://github.com/dobesv/harnx/tree/main/example_config)

This directory includes:
- `config.yaml` with recommended global settings.
- `clients/` examples for OpenAI, Claude, Gemini, Bedrock, Azure, Vertex AI, and more.
- `tool_servers/` examples for filesystem, shell, and web search.
- `agents/` examples for interactive assistants and sub-agents (auto-registered as NATS delegation toolsets).
