# coding

A capable, self-contained coding assistant for harnx. Ideal for solo coding
sessions when you want a single smart agent rather than the full Pantheon
multi-agent orchestration overhead.

## What's included

| Agent | Model | Role |
|-------|-------|------|
| `coder` | claude-sonnet-5-5 | Main coding assistant |
| `compact-coder` | gpt-6-luna | Context compaction for long sessions |

See [compaction prompt design](../../docs/agents/prompts.md#compaction-prompt-design)
for retention priorities, research sources, and evaluation guidance.

## Quick start

Install from GHCR (replace `v0.1.0` with the current release):

```sh
harnx-pkg add ghcr.io/dobesv/harnx-packages/coding v0.6.2
```

Use a harnx build containing the model and client updates accompanying this package refresh.
Configure any one of Gemini, Claude, Codex, OpenAI API, or Bedrock; both agents
have fallbacks for every provider. For a ChatGPT subscription, run `codex login`.
For API-key access, set the applicable key in `~/.local/share/harnx/.env`:

```sh
CLAUDE_API_KEY=sk-ant-...
OPENAI_API_KEY=sk-...
GEMINI_API_KEY=AIza...
BEDROCK_API_KEY=...     # Amazon Bedrock API key
```

Run the coder:

```sh
harnx coder
```

## Model fallbacks

Both chains prefer Codex subscription access immediately before the equivalent
OpenAI API model:

| Agent | Ordered model chain |
|-------|---------------------|
| `coder` | Sonnet 5.5 → Codex Sol 6.2 → OpenAI Sol 6.2 → Gemini 4 Hydrogen → Bedrock GLM 5.3 |
| `compact-coder` | Codex Luna → OpenAI Luna → Bedrock Luna → Gemini 3.5 Flash-Lite → Haiku 5.5 |

Sol 6.2 preserves coding quality when Sonnet is unavailable; Luna and Flash-Lite
keep compaction inexpensive. Haiku 5.5 supplies a lower-cost Claude compaction
fallback with a 1M context window. Opus overrides use 5.5.

The `clients/*.yaml` files inherit model metadata from harnx's shared
catalog. The Bedrock client uses the OpenAI-compatible endpoint in `us-east-1`
and an API key, not the AWS SigV4 credential chain. Region, model entitlement,
context limits, and subscription quotas still apply. Fallback handles missing
credentials, authentication errors, exhausted retries, specific model availability
errors, and incompatible input. Generic malformed HTTP 400/404 requests still
stop the turn. Optional direct Z.AI routing uses `ZAI_API_KEY` and the
[example package patch](zai.patch.example.yaml), retaining the Bedrock fallback.

For the dated selection rationale and provider sources, see the
[Pantheon model policy](https://github.com/dobesv/harnx/blob/main/packages/pantheon/MODELS.md).

## What the coder can do

- Read and write files in your local repo
- Run shell commands (tests, linters, builds, git)
- Search the web and official library docs
- Search GitHub for code examples
- Track multi-step tasks with local plans

## Overriding the model

To change the model without editing package files (which are overwritten on
update), use a patch file placed next to the installed package directory:

```
~/.config/harnx/packages/coding.patch.yaml
```

```yaml
agents:
  - 'if .name == "coder" then .model = "codex:gpt-6.2-sol" end'
  - 'if .name == "compact-coder" then .model = "gemini:gemini-3.5-flash-lite" end'
```

To use Claude Opus for harder problems:

```yaml
agents:
  - 'if .name == "coder" then .model = "claude:claude-opus-5-5" end'
```

## Tool servers

The package includes ready-to-use tool server configs in `tool_servers/`. Bundled native toolset servers run directly, while external stdio servers use a bridge adapter. All servers are automatically active when the package is installed — you don't need to copy or symlink anything.

> **Don't edit files inside the package directory.** They will be overwritten
> when you run `harnx-pkg update`. To customise a server, create a file with
> the same name in `~/.config/harnx/tool_servers/` — your top-level config
> takes precedence over the package's copy.

### Bundled tool servers (under tool_servers/)

| Server | Namespace | Requires | Notes |
|--------|-----------|----------|-------|
| `bash.yaml` | `bash_*` | None (bundled binary) | Shell execution. Opts into common system, development-tool, and repository allow batches plus explicit app paths. Uses in-process tool middleware with `proxy_auth` for GitHub/Atlassian credential injection. Also declares the `github-attribution` middleware, which matches the Pantheon `bash_gh_*` comment tools and does nothing here because this package ships none; see [GitHub comment attribution footer](../../docs/middleware/github-attribution.md). |
| `proxy_auth.yaml` | `proxy_auth_*` | None (bundled binary) | Long-lived GitHub/Atlassian auth proxy tool service. Provides `proxy_auth_environment` used by bash middleware. |
| `fs.yaml` | `fs_*` | None (bundled binary) | Filesystem read/write. Opts into repository and development-tool allow batches. |
| `plans.yaml` | `plans_*` | None (bundled binary) | NATS-backed plan/task tracking using canonical `cid:plan:` URLs. |
| `time.yaml` | `time_*` | None (bundled binary) | Current time and wait utilities. |
| `fetch.yaml` | `fetch_*` | None (bundled binary) | Fetches URLs as markdown, text, or JSON, and PNG, JPEG, GIF, or WebP images up to 5 MiB. No API key. |
| `exa.yaml` | `exa_*` | None (bundled binary) | Web search via Exa. Requires `EXA_API_KEY`. |
| `context7.yaml` | `context7_*` | Node.js / npx | Library docs lookup. No API key. |
| `grep.yaml` | `grep_*` | None (bundled binary) | GitHub code search via grep.app. No API key. |
| `attachments.yaml` | `attachments_*` | None (bundled binary) | NATS-backed attachment storage using canonical `cid:media:` URLs. |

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
# ~/.config/harnx/packages/coding.patch.yaml
tool_servers:
  # Each entry is a jq expression; .name is the server name.
  # The expression receives the full server config as JSON and returns it modified.

  # Append a custom executable path to the bash server:
  - 'if .name == "bash" then .args += ["--allow-exec", "/opt/company-tools/bin"] end'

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
