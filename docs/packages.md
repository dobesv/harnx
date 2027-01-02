# Package System

The harnx package system lets you install agent/MCP/client config bundles from git repositories or OCI registries using `harnx-pkg`.

## Installation

Packages are installed into `~/.config/harnx/packages/` (or the path set by `HARNX_CONFIG_DIR`).

### Install from git

```sh
harnx-pkg add https://github.com/owner/my-agents.git v1.0.0
```

The last path component of the URL becomes the package name (e.g. `my-agents`). Override with `--name`:

```sh
harnx-pkg add https://github.com/owner/my-agents.git v1.0.0 --name my-pkg
```

Install only a subdirectory of the repo:

```sh
harnx-pkg add https://github.com/owner/monorepo.git v2.1.0 --subpath packages/my-agent
```

### Install from a local repo (for development/testing)

```sh
harnx-pkg add file:///path/to/local/repo v1.0.0
```

### Install from OCI registry

```sh
harnx-pkg add ghcr.io/owner/my-agents v1.0.0
# or
harnx-pkg add oci://ghcr.io/owner/my-agents v1.0.0
```

## Semver tag requirement

All version tags must be strict semver with a `v` prefix: `v<major>.<minor>.<patch>`.

- ✅ `v1.2.3`
- ❌ `1.2.3` — missing `v` prefix
- ❌ `v1` — not full semver
- ❌ `v1.2.3-beta` — pre-release not allowed
- ❌ `latest` — not semver

## Listing installed packages

```sh
harnx-pkg list
```

Output example:
```
my-agents                git https://github.com/owner/my-agents.git @ v1.2.3
other-pkg                oci ghcr.io/owner/other-pkg @ v0.5.0
```

## Checking for updates

```sh
harnx-pkg check-for-updates           # check all packages
harnx-pkg check-for-updates my-agents # check a specific package
```

## Updating packages

```sh
harnx-pkg update           # update all packages to latest semver tag
harnx-pkg update my-agents # update a specific package
```

Updates always use the same source type and URL recorded in `manifest.yaml`.

## Removing packages

```sh
harnx-pkg remove my-agents
```

This deletes the package directory. Session transcripts referencing the package's agents are preserved.

## On-disk layout

```
~/.config/harnx/packages/
  my-agents/
    manifest.yaml          # Written by harnx-pkg at install time
    package.yaml           # Optional metadata from the package itself
    agents/                # .md files — one per agent
    skills/                # One folder per skill, each with a SKILL.md
    tool_servers/          # .yaml files — tool server configs (native & bridged MCP)
    clients/               # .yaml files — client configs
    script_tools/          # .yaml files — custom script tool definitions (one per file)
    bash_tools/            # .yaml files — shell command templates loaded by harnx-bash-tools
    scripts/               # Bundled scripts/assets referenced via $HARNX_PACKAGE_DIR
  my-agents.patch.yaml     # Optional local overrides (sibling to the dir)
```

`harnx-pkg` copies all files in the package into its install directory; Harnx
and individual tool servers decide which subdirectories they load (for example,
`harnx-bash-tools` loads `bash_tools/*.yaml` from `HARNX_PACKAGE_DIR`). Tool
servers receive `HARNX_PACKAGE_DIR` pointing to the installed package directory,
so bundled scripts in directories like `scripts/` can be referenced via
`$HARNX_PACKAGE_DIR` regardless of install location. See
[Bash Toolset Server](bash-mcp-server.md#shell-command-templates) and the
[`harnx-bash-tools` README](../crates/harnx-bash-tools/README.md#shell-command-templates)
for command template and sandbox grant details.

If package directories resolve to the same canonical path (for example, through
symlink aliases), Harnx loads tool servers, clients, and script tools from that
path once. The first package name in sorted order wins; aliases are skipped with
a warning.

## Namespacing

Package agents and servers are automatically namespaced to avoid collisions with top-level configs and with each other.

| What | On-disk name | Runtime name | Tool name visible to agent |
|------|-------------|-------------|----------------------------|
| Agent `coder.md` in `my-pkg` | `packages/my-pkg/agents/coder.md` | `my-pkg/coder` | `my-pkg__coder_session_prompt` (plus `..._session_new`, `..._session_send`, `..._session_wait`, `..._session_load`, `..._session_cancel`) |
| Package tool server `fs.yaml`, used by an agent in `my-pkg` | `packages/my-pkg/tool_servers/fs.yaml` | `my-pkg__fs` | `fs_read` |
| Package tool server `fs.yaml`, used by an agent outside `my-pkg` | `packages/my-pkg/tool_servers/fs.yaml` | `my-pkg__fs` | `my-pkg__fs_read` |
| Top-level tool server `fs.yaml` | `tool_servers/fs.yaml` | `fs` | `fs_read` |

Package separators become `__` in tool names. Harnx keeps the server/tool separator as `_`.

Tool names are prefixed `<server_name>_<tool_name>` at registration, where `server_name` is the config filename stem (e.g., `tool_servers/exa.yaml` → `exa`). A native port replacing an external MCP server must keep the same server name and tool names to remain a drop-in — agents reference the prefixed names directly (e.g., `exa_web_search_exa`).

Add native tool servers through `tool_servers/`. To use an external MCP server, add its bridge configuration there as well; the bridge publishes the MCP tools through the same naming and routing path. Pass `--enable-tool <glob>` in a server's `args:` to restrict which tools are published and callable (repeatable for multiple patterns). Patterns match against raw tool names before package prefixing:

```yaml
# packages/my-pkg/tool_servers/bash.yaml
command: harnx-bash-tools
args:
  - --allow-repo-work
  - --enable-tool
  - deploy_*
  - --enable-tool
  - status
```

Without `--enable-tool`, all tools from the server are published.

### Naming Convention

The names of agents, servers, and clients are derived from their **filename stems** (extension stripped):

- **Agents**: `agents/coder.md` becomes `coder`.
- **Tool Servers**: `tool_servers/fs.yaml` becomes `fs`.
- **Skills**: the folder `skills/release/` becomes `release`, and its `SKILL.md` must declare the same `name:`. See [Skills](agents/tools.md#skills).
- **Clients**: `clients/openai.yaml` becomes `openai`.
- **Script Tools**: `script_tools/*.yaml` define custom in-process script tools. Unlike agents, tool servers, and clients, package script tools use their declared `name:` field directly and are not prefixed with the package name. The tools a script calls, though, resolve in the calling agent's package scope: a script tool that calls a bare `bash_gh_pr_view` works for agents in its own package, but an agent outside it gets "no such command". See the [Script Tools Guide](script-tools.md).

For agents, tool servers, skills, and clients, the name is prefixed with the package name: `<package>/<stem>`. For example, `my-pkg/openai`. Any `name:` field inside an agent, tool server, or client file is ignored.

Package clients inherit model limits, prices, capabilities, and request patches
from the shared `crates/harnx/models.yaml` catalog. Name the block you want with
`model_catalog:`, which works for any client type and any filename:

```yaml
type: openai-compatible
model_catalog: bedrock
api_base: https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1
```

Omit it and the filename decides instead: a client's type picks its own block,
`codex` borrows OpenAI's, and an `openai-compatible` client matches a provider
by filename prefix, so `bedrock.yaml` and `bedrock-us.yaml` both inherit Bedrock
even when qualified as `my-pkg/bedrock`. That fallback predates `model_catalog`
and remains only for compatibility; prefer naming the catalog, since the
filename rule quietly gives `deepseek-proxy.yaml` the DeepSeek catalog and
quietly denies one to `aws-prod.yaml`.

Explicit `models:` entries override catalog entries of the same name, replacing
them outright rather than merging field by field — an entry that omits
`input_price` has no price at all. They are unnecessary for models already in
the catalog.

When adding package model defaults, update shared catalog metadata rather than
copying it into each package. Reasoning aliases generated by
`scripts/model_variants.py` also need their generation rule updated, or a catalog
refresh can replace a hand-edited alias. The shipped-agent model test exercises
package namespacing, metadata inheritance, and single-provider fallback chains.

### Within-package `use_tools` references

When an agent inside a package references tools from the same package, write them exactly as you would for a top-level agent — using the bare server name:

```yaml
# packages/my-pkg/agents/coder.md frontmatter:
use_tools:
  - fs_read   # refers to my-pkg's own tool_servers/fs.yaml — no prefix needed
```

When the agent is active, harnx scopes tool discovery to that agent's package: same-package servers are registered under their bare names, so `fs_read` matches correctly. The LLM sees the tool as `fs_read`, not `my-pkg__fs_read`.

Skills in the package use the same bare names. Those keep referring to the package's own tools when an agent outside the package lists the skill. See [Skill tools](agents/tools.md#skill-tools).

To reference a tool from a **different** package, use the full prefixed name:

```yaml
use_tools:
  - fs_read            # own package's fs server
  - other-pkg__db_query     # another package's db server
```

## Local patch files

You can override any package's configuration by creating a patch file next to the package directory:

```
~/.config/harnx/packages/my-agents.patch.yaml
```

### Patch file format

Patch files use **jq filter strings** to modify package configurations. Each entry in `agents`, `clients`, and `tool_servers` is an array of filters. Each filter receives the full configuration object for the respective entity and must return the modified version.

```yaml
agents:
  - '.model = "claude:claude-sonnet-5-6"'          # applies to every agent
  - 'if .name == "coder" then .model_fallbacks = ["openai:gpt-6.2-sol"] end'

clients:
  - 'if .name == "claude" then .api_key = "sk-..." end'

tool_servers:
  - 'if .name == "fs" then .enabled = false end'
```

- **Matching**: Use `if .name == "..." then ... end` for exact matching, or `if (.name | test("...")) then ... end` for pattern matching. The `else .` (pass through unchanged) is implicit when omitted.
- **Context**: Patches match against the **bare name** (filename stem), not the qualified package form. This applies to agents, clients, and tool servers.
- **Chaining**: Filters are applied in sequence, each on the previous one's output.
- **Failures**: A filter that fails is not skipped. A failed `tool_servers` filter stops Harnx at startup, and a failed `agents` filter stops that agent from loading. A failed `clients` filter drops the client, and only the log and `harnx validate` report it. Run `harnx validate` after editing a patch file to check all three (see [Validating configuration](configuration/validation.md)).

## manifest.yaml schema

Written by `harnx-pkg` at install time. Do not edit manually.

```yaml
name: my-agents
source:
  type: git             # or: oci
  url: https://github.com/owner/my-agents.git
  tag: v1.2.3
  commit: abc123def456...
  subpath: null         # or: "packages/my-agent"
installed_at: "2025-01-15T10:30:00Z"
```

## package.yaml schema

Optionally provided by the package upstream.

```yaml
name: my-agents
description: "Does something useful"
harnx_min_version: "0.30.0"
homepage: https://example.com
license: MIT
version: v1.2.3
```

`harnx_min_version` records the oldest `harnx` release the package works with
(`PackageMetadata::harnx_min_version` in `crates/harnx-core/src/package.rs`). It
is advisory metadata validated as a known key, not enforced by `harnx-pkg` at
install time. Bump it whenever package agents, clients, or tool configs adopt a
new front-matter/config key or require a new runtime feature (for example,
`max_compactions_without_input` in `0.38.0`): older `harnx` releases ignore
unrecognized config keys at runtime and `harnx validate` reports them as
`unknown-key` errors (see [Validating configuration](configuration/validation.md)).
