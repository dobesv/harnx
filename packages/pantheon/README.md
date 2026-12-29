# pantheon

The Pantheon compound-engineering agent suite for harnx. Provides a complete
multi-agent system for software engineering tasks: an orchestrator that breaks
work into plans, specialist workers that execute tasks, verifiers that check
results, and a multi-agent code review pipeline.

## What's included

### Orchestrators

| Agent | Model | Role |
|-------|-------|------|
| `sisyphus` | claude-opus-5-6 | Main assistant — persistent task executor. Breaks tasks into plans, delegates to specialists, runs quality gates. |
| `daedalus` | claude-opus-5-6 | Strategic planner — interviews users, researches codebases, produces implementation plans, then hands off to Atlas. |
| `atlas` | claude-opus-5-6 | Plan execution orchestrator — takes Daedalus plans and drives them to completion via specialist delegation. |

### Product Discovery and Design

Coeus interviews you about a product idea, then validates the problem or opportunity
and writes a decision brief to support prioritization. It delegates customer feedback
analysis to Pendo, competitive research to Scout, prior work and market context
to Pytheas and Librarian, and brief review to Elenchus. Five Chorus personas
simulate feedback from a teacher, administrator, student, curriculum lead, and
IT administrator. If you accept the handoff, Techne turns the validated problem into a
feature specification with acceptance criteria and designs from Iris for Aporia to review.
Techne interviews you about unresolved design choices and asks you to review the saved spec.
It uses repository research to check feasibility and leaves implementation choices open.
Once you confirm the spec or waive review, you can choose either path.

- Ask **Daedalus** for a separate implementation plan. A planning-only request ends with the
  reviewed plan. If you also ask for execution, Daedalus requests approval to hand it to **Atlas**.
- Ask **Sisyphus** to plan and implement the feature directly.

Daedalus and Sisyphus plan work that is larger than one quick review as a sequence of small
pull requests, each able to merge by itself. Atlas and Sisyphus deliver one at a time: they
push a branch, give you the link and stop. When that pull request merges, the branch watch
wakes the session and it starts the next one from the updated default branch. Ask for a
single pull request, or for stacked branches, when you want those.

To iterate from a checkout, run these commands from the repository root with the
workspace binaries on `PATH` and a configured model provider. Harnx starts its
local worker and broker when no remote NATS server is selected.

```sh
harnx validate --package packages/pantheon --tools skip
export HARNX_CONFIG_DIR="$(mktemp -d)"
mkdir -p "$HARNX_CONFIG_DIR/packages"
ln -s "$PWD/packages/pantheon" "$HARNX_CONFIG_DIR/packages/pantheon"
env -u HARNX_CONFIG_FILE -u HARNX_NATS_SERVER harnx --agent pantheon/coeus
```

The validation command runs the [offline agent cases](../../docs/configuration/validation.md#offline-package-agent-tests)
with fixture tool inventories. Starting an interactive session uses the local broker.

For a fixture-only run, try this prompt:

> Assess printable exit tickets for middle-school math teachers. F1 and F2 are
> synthetic reports from teachers who need a paper backup when devices fail. F3
> is a synthetic report from a teacher who wants to avoid grading by hand. Use
> these records for demand, gather simulated Chorus feedback, and ask Elenchus
> to review the saved brief. Skip live research for this run.

Live web search needs `EXA_API_KEY`. A local checkout gives Pytheas a source for
feasibility research. With the bundled [local review server](../../docs/deployment/review.md),
Coeus can invite review of its brief, Techne of its feature spec, and Daedalus of its plan.
Submit comments in the browser to send them back to the agent as part of the interview.

Pendo can analyze supplied text or Harnx attachments. For live Listen access,
configure a read-only MCP bridge as the top-level server `pendomcp` and append
the tools it exposes to Pendo's grants in `packages/pantheon.patch.yaml` under
`HARNX_CONFIG_DIR`. Set the bridge's credentials separately and supply the
subscription ID when the bridge requires it.

```yaml
agents:
  - >-
    if .name == "pendo" then
      .use_tools += ["pendomcp_getIdeas", "pendomcp_getFeedbackItems", "pendomcp_getFeedbackInsights"]
    end
```

### Specialist Workers

| Agent | Model | Best For |
|-------|-------|----------|
| `hermes` | gpt-6-luna | Quick fixes, one-liners, config tweaks, mechanical chores |
| `arachne` | claude-sonnet-5-6 | Well-specified changes that follow existing patterns, test fixes, dependency updates |
| `hephaestus` | claude-opus-5-6 | The default implementer: work that needs judgment, large refactors, migrations, hard debugging |
| `plato` | gpt-6.2-astra:max | Architecture, data modeling, complex algorithms |
| `iris` | gemini-helium | UI, frontend, visual engineering |
| `apollo` | gemini-helium | Creative solutions, novel UX |
| `peitho` | gemini-helium | Documentation, READMEs, release notes |

`hermes`, `arachne`, `hephaestus` and `plato` share the core engineering tools
and differ in model strength and cost, cheapest first. The orchestrators pick
the lowest one that fits the task and default to `hephaestus`.

### Research & Quality

| Agent | Model | Role |
|-------|-------|------|
| `pytheas` | gemini-helium | Reconnaissance — fast codebase + GitHub/issue context lookup |
| `zosimus` | gpt-6.2-sol | Deep investigation — bug reproduction, hypothesis validation |
| `librarian` | gemini-helium | External knowledge — web search, docs, GitHub |
| `oracle` | gpt-6.2-astra:max | Architectural decisions and consultation |
| `argus` | gemini-helium | Independent verification — PASS/FAIL with evidence |
| `mnemosyne` | gemini-helium | Knowledge compounding — reconciles durable knowledge into the authoritative docs, instructions, comments and tests |
| `clio` | gemini-helium | Git operations — squash, rebase, push |

### Code Review Pipeline (Aristarchus)

`aristarchus` orchestrates a full multi-agent PR review:

- **12 Muse specialists**: Calliope (quality), Euterpe (conventions), Thalia (testing), Melpomene (security), Polyhymnia (privacy), Erato (UI/a11y), Terpsichore (refactoring, docs and mechanical conformance), Urania (architecture), Nemesis (reliability), Opis (performance), Tyche (deployment), Laocoön (upstream dependency changes)
- Selects reviewers by changed file kind: code and tests get the core Muses plus applicable specialists, with a proportionate Urania approach review for code, architectural test changes, and docs that change system contracts or structure; docs get Euterpe and Terpsichore; mechanical changes get Terpsichore; dependency-only updates get Laocoön, which inspects published artifacts without executing package code. Mixed changes combine the applicable reviewers. Agent prompts and instructions count as code.
- Reviews look for simpler approaches, unnecessary scope, vacuous or costly tests, and safe removal of obsolete code, tests, and docs. Requirement adjustments are explicit options with benefits and lost guarantees; they never silently change the acceptance criteria. Useful improvements can remain non-blocking.
- **3 Judges**: Minos, Rhadamanthus, Aeacus — independently assess findings with consensus voting; skipped when completed Muse reviews report no findings
- Stores specialist findings, independent Judge votes and the final verdict in ordinary bounded plan notes. Read `review-result` and follow its continuation links. See [review records](REVIEW.md).

### Compaction Agents

`compact-dev`, `compact-researcher`, `compact-planner`, `compact-reviewer`,
`compact-argus`, `compact-mnemosyne`, `compact-reliability`, `compact-deploy` —
lightweight context-compression agents (gpt-6-luna) used to keep
long conversations within token limits.

`atlas`, `coeus`, `daedalus`, `hephaestus`, `iris`, `pytheas`, `sisyphus` and
`techne` can also compact their own context with `harnx_agent_session_compact`. A
context-size note at 180,000 tokens prompts them to do it at a natural break,
and their automatic threshold is set higher as a backstop.

See [compaction prompt design](../../docs/agents/prompts.md#compaction-prompt-design)
for retention priorities, research sources, and evaluation guidance.

---

## Quick start

Install from GHCR (replace `v0.1.0` with the current release):

```sh
harnx-pkg add ghcr.io/dobesv/harnx-packages/pantheon v0.6.6
```

Use a harnx build containing the model and client updates accompanying this package refresh.
Configure any one of the five core clients; every agent, including compaction,
has a fallback for each provider. For a ChatGPT subscription, run `codex login`.
For API-key access, set the applicable key in `~/.local/share/harnx/.env`:

```sh
CLAUDE_API_KEY=sk-ant-...
OPENAI_API_KEY=sk-...
GEMINI_API_KEY=AIza...
BEDROCK_API_KEY=...   # Amazon Bedrock API key
```

Hermes also tries direct MiniMax M3.1 Flash after Luna when `MINIMAX_API_KEY`
is configured. Optional direct Z.AI routing uses `ZAI_API_KEY` and the
[example package patch](zai.patch.example.yaml); Bedrock remains in the chain.
See the [model policy](MODELS.md) for setup and request compatibility behavior.

Run Sisyphus:

```sh
harnx sisyphus
```

Or start the Daedalus planning pipeline for a new feature:

```sh
harnx daedalus
```

---

## Client configs included

The package ships five client configs:

| File | Access |
|------|--------|
| `clients/codex.yaml` | ChatGPT subscription via `codex login` and `~/.codex/auth.json` |
| `clients/openai.yaml` | OpenAI API via `OPENAI_API_KEY` |
| `clients/claude.yaml` | Anthropic API via `CLAUDE_API_KEY` |
| `clients/gemini.yaml` | Gemini API via `GEMINI_API_KEY` |
| `clients/bedrock.yaml` | Non-Anthropic Bedrock models via `BEDROCK_API_KEY` |

Clients inherit model metadata from harnx's shared catalog. Codex immediately
precedes the equivalent OpenAI API model in every fallback chain.
See [model selection and fallback policy](MODELS.md) for the complete roster,
cost tiers, sources, and availability limits.

---

## Overriding models

The package ships with sensible public-release defaults. To override agent
settings without editing package files (which are overwritten on update), use a
**patch file** placed next to the installed package directory:

```
~/.config/harnx/packages/pantheon.patch.yaml
```

### Patch file format

Each field in the patch file (`agents`, `clients`) is an array
of jq expressions. Each expression receives the full config struct as JSON and
returns it modified; use `if .name == "..." then ... end` to target specific
entries (the `else .` is implicit when omitted).

```yaml
agents:
  - '.model = "claude:claude-opus-5-6"'   # override model for every agent
  - 'if .name == "hephaestus" then .model = "openai:gpt-6.2-astra" end'
  - 'if .name == "zosimus" then .model = "openai:gpt-6.2-astra" end'
```

### Use a different model

Override per-agent or set all at once:

```yaml
# ~/.config/harnx/packages/pantheon.patch.yaml
agents:
  - '.model = "codex:gpt-6.2-sol"'   # replace every agent's model
```

### Using the Bedrock client

The included client uses Bedrock's OpenAI-compatible Chat Completions endpoint.
Set `BEDROCK_API_KEY` to an Amazon Bedrock API key (bearer token).
This client does not use the AWS SigV4 credential chain.

If you use a different region, override `api_base` in the patch file and check
that region's model availability:

```yaml
clients:
  - 'if .name == "bedrock" then .api_base = "https://bedrock-runtime.eu-west-1.amazonaws.com/openai/v1" end'
```

Agents automatically try their configured fallbacks when credentials fail or
retries are exhausted. No model override is needed just because you lack Bedrock.

---

## Shared prompt fragments

The `agents/shared/` directory contains reusable prompt fragments included by
agents via the `variables` system. These cover:

- Agent identity/instructions for each specialist
- Tool usage guides (shell execution, ast-grep search, ast-grep rewrite)
- Cross-cutting protocols (output style, natural writing style, repo documentation
  discovery, quality review gate and delivery, issue tracker lookup, async delegation)

You can override individual shared files by creating matching files in your
local `~/.config/harnx/agents/shared/` directory.

When editing a fragment, don't restate what the model already receives from tool
descriptions: the bash tools, the `<agent>_session_*` tools (which also carry
each target agent's `description:`) and the `bash_tools/` templates describe
their own parameters and results. A fragment should hold only policy the tools
can't express, such as when to prefer one tool or how long to keep waiting.
The shipped-agent tests exercise package loading, prompt assembly and branches,
and tool selection.

Use cases in `agent_tests/` to check which tools an agent receives and how its
prompt changes when a server advertises different tools. Share inventories
under `agent_tests/fixtures/` across agents with different grants. Prefer a
short marker that distinguishes two branches over a quotation from a shared
fragment.

---

## Pushed-branch reviews

`tool_servers/reviews.yaml` runs `harnx-review` in local mode (no `--auth-config`) as the `reviews` tool server.
Atlas and Sisyphus open a review page for a pushed branch with `reviews_link`; a submitted
review arrives in the session as a new message, and they answer it with `reviews_reply` and
`reviews_resolve`. Use `reviews_feedback` to retrieve complete submitted feedback, including
large reviews that need revision-pinned pages. The server needs `HARNX_REVIEW_GITHUB_TOKEN_FILE` in the worker's
environment. See [Deploying harnx-review](../../docs/deployment/review.md#local-mode-single-user-tool-server).

A team can run one hosted harnx-review on the shared NATS account instead. Workers reach it
only when they run without `--manage-servers` in the same `HARNX_SERVER_SCOPE`; a worker
that manages its own servers keeps using this per-worker instance. See
[Workers that use the hosted toolset](../../docs/deployment/review.md#workers-that-use-the-hosted-toolset).

## Plan publishing

When a stored plan is used for a PR delivery, Clio renders it as public-safe
Markdown and publishes it to `refs/plans/<branch>` via the `bash_publish_plan`
tool (`bash_tools/publish_plan.yaml` + `scripts/publish_plan.py`), then adds
`Plan: <blob URL>` to the delivery commit message next to `Plan-Id:`. The
publisher takes the Markdown as a parameter, scans it for secrets and email
addresses, checks the GitHub destination and repository visibility, and pushes
a snapshot on top of the remote plan ref (non-force, reusing the commit when
the tree is unchanged). The published Markdown links to adjacent HTML visual
files by relative path. The publisher checks their bytes against their CID
hashes and applies the same content scan to each file. Flagged content stops publication so
Clio can sanitize and retry.

---

## Tool servers

The package includes ready-to-use tool server configs in `tool_servers/`. Bundled native toolset servers run directly, while external stdio servers use a bridge adapter. All servers are automatically active when the package is installed — you don't need to copy or symlink anything.

> **Don't edit files inside the package directory.** They will be overwritten
> when you run `harnx-pkg update`. To customise or disable a package server, use a
> patch file (`~/.config/harnx/packages/pantheon.patch.yaml`; see
> [Local patch files](../../docs/packages.md#local-patch-files)). A file with the
> same name in `~/.config/harnx/tool_servers/` doesn't replace the package's
> server: both load and run side by side.

### Bundled tool servers (under tool_servers/)

| Server | Namespace | Requires | Notes |
|--------|-----------|----------|-------|
| `bash.yaml` | `bash_*` | None (bundled binary) | Shell execution and the `publish_plan` tool for publishing plans on delivery. Opts into common system, development-tool, and repository allow batches plus explicit app paths. Uses in-process tool middleware: `proxy-auth` injects GitHub/Atlassian credentials before exec/spawn, and `github-attribution` appends an attribution footer (harness, agent, `client:model`, short session ID) to comments posted through `bash_gh_issue_comment`, `bash_gh_pr_comment` and `bash_gh_pr_reply`. Those tools need ambient `gh` credentials; raw `gh`/`curl` posts get no footer. Opt out per agent with `- name: github-attribution` / `enabled: false` in front matter `middleware:`; see [GitHub comment attribution footer](../../docs/middleware/github-attribution.md). |
| `proxy_auth.yaml` | `proxy_auth_*` | None (bundled binary) | Long-lived GitHub/Atlassian auth proxy tool service. Provides `proxy_auth_environment` used by bash middleware. |
| `fs.yaml` | `fs_*` | None (bundled binary) | Filesystem read/write. Opts into repository and development-tool allow batches. |
| `plans.yaml` | `plans_*` | None (bundled binary) | NATS-backed plan/task/note management using canonical `cid:plan:` URLs. |
| `time.yaml` | `time_*` | None (bundled binary) | Current time and wait/sleep utilities. |
| `fetch.yaml` | `fetch_*` | None (bundled binary) | Fetches URLs as markdown, text, or JSON, and PNG, JPEG, GIF, or WebP images up to 5 MiB. No API key. |
| `exa.yaml` | `exa_*` | None (bundled binary) | Web search via Exa. Requires `EXA_API_KEY`. |
| `context7.yaml` | `context7_*` | Node.js / npx | Library docs lookup. No API key. |
| `grep.yaml` | `grep_*` | None (bundled binary) | GitHub code search via grep.app. No API key. |
| `attachments.yaml` | `attachments_*` | None (bundled binary) | NATS-backed attachment storage using canonical `cid:media:` URLs. |
| `github_pr.yaml` | `github_pr_*` | GitHub credentials (`GH_TOKEN`, `GITHUB_TOKEN`, or `gh auth login`) | Watches, reads and writes GitHub pull requests via `harnx-github-pr-tools` with `linger: never`. Uses `github-pr-attribution` middleware (`middleware/github-attribution.py`) to append the attribution footer to `github_pr_comment_on_pull_request` (opt out with `- name: github-pr-attribution` / `enabled: false`). See [GitHub pull request tools](../../docs/github-pr-tools.md). |

### Optional credential tool servers (`example_config/credential-tools/`)

AWS and Kubernetes credential providers are available as opt-in templates in `example_config/credential-tools/`. To enable scoped AWS or Kubernetes access in this package without mounting host credential directories, copy `aws_creds.yaml`/`aws-creds.py` or `k8s_creds.yaml`/`k8s-creds.py` into this package's `tool_servers/` and `middleware/` directories (see `example_config/credential-tools/README.md`).

Add your Exa key to `~/.local/share/harnx/.env`:

```sh
EXA_API_KEY=...
```

Get a key at [exa.ai](https://exa.ai).

### Customising tool server config

Since package files are read-only, use the patch file to customise tool servers:

```yaml
# ~/.config/harnx/packages/pantheon.patch.yaml
tool_servers:
  # Each entry is a jq expression; .name is the server name.
  # The expression receives the full server config as JSON and returns it modified.

  # Append custom paths to the bash server:
  - 'if .name == "bash" then .args += ["--allow-exec", "/opt/company-tools/bin", "--allow-rwx", "~/.codescene"] end'

  # Disable a server you don't want:
  - 'if .name == "exa" then .enabled = false end'
```

Available fields you can set per server with jq:

| Field | Effect |
|-------|--------|
| `.enabled` | Enable or disable the server (`true`/`false`) |
| `.args` | Replace the args list entirely |
| `.args += [...]` | Append args after the existing args |
| `.env.KEY = "value"` | Set an environment variable on the server process |
| `.linger` | Set idle timeout in seconds or `"never"`; `null` uses worker default |


---

## Customizing pantheon agents for your environment

Shipped Pantheon agents provide a Harnx-native baseline: they are sandbox-aware but cluster-agnostic. They omit cluster-specific infrastructure details such as internal git credential helpers, proxy endpoints, and private tool servers.

To adapt agents to your deployment without forking the package, use a local patch file. See the canonical specification in [Local patch files](../../docs/packages.md#local-patch-files) in `docs/packages.md`.

### Patch file location

Place the patch file as a sibling to the installed package directory:

```
<config_dir>/packages/pantheon.patch.yaml
```

For example, `~/.config/harnx/packages/pantheon.patch.yaml` for a local user install, or `/etc/harnx/config/packages/pantheon.patch.yaml` in container deployments.

The patch file survives `harnx-pkg update`. When applied, `harnx-pkg list` marks the package as `[patched]`.

### Patch file format

The patch file is a YAML document with `agents:`, `clients:`, and `tool_servers:` arrays of jaq/jq filter strings. Each filter receives the serialized JSON configuration for an item as `.` and outputs the modified object.

Filters match on the bare name `.name` (for example, `"atlas"` or `"clio"`, not `"pantheon/atlas"`). If an `if` expression omits an `else` branch, unmatched items pass through unchanged.

```yaml
# <config_dir>/packages/pantheon.patch.yaml
agents:
  # Add a cluster tool to an agent
  - 'if .name == "atlas" then .use_tools += ["my_cluster_tool"] end'

  # Append cluster guidance to an agent prompt
  - 'if .name == "clio" then .prompt += "\n\n## Cluster git\n<your sidecar/credential instructions>" end'

  # Add an inline variable and reference it in the prompt
  - 'if .name == "atlas" then .variables += [{"name": "cluster_notes", "description": "Cluster information", "default": "Internal docs: https://wiki.internal"}] | .prompt += "\n\n{{cluster_notes}}" end'
```

Cluster-specific git-credential guidance belongs in this patch file. Shipped agents intentionally omit git-credential instructions because credential delivery mechanisms (sidecars, volume mounts, credential helper binaries) differ across Kubernetes environments.

### Caveats

1. **Overriding file-backed variables**: Shipped agents use `path:` entries in `.variables` to load prompt fragments from disk. To replace a file-backed variable with inline text in a patch, set `.path = null` AND set `.default`:
   ```yaml
   agents:
     - 'if .name == "atlas" then (.variables[] | select(.name == "atlas_core")) |= (.path = null | .default = "Custom instructions") end'
   ```
   If `.path` remains non-null, Harnx loads the file and ignores `.default`.
2. **Literal substitution**: Text injected into `.default` is substituted literally into `{{var}}` placeholders. It is not re-evaluated as a MiniJinja template.
3. **Fragment file path restrictions**: Fragment files referenced by `path:` must live inside the package directory (`..` path traversal is rejected). Setting an inline `.default` in your patch file is the zero-fork option.
