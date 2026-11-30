# LLM Providers Reference

This document provides a complete reference for every supported LLM provider in `harnx`.

## Global Client Configuration

All clients support these common fields:

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `patch` | Regex-based patches for API requests (url, headers, body). | N/A |
| `extra` | Provider-specific extra configuration. | N/A |
| `system_prompt_prefix` | List of strings prepended to all system prompts for this client (each item is a separate paragraph). | N/A |
| `models` | List of manual model definitions. | N/A |

> **Note on Environment Variables:** The `{NAME}` prefix in environment variables is the client's **filename stem, uppercased as-is** — env var names are built as `${NAME}_${FIELD}` with no character substitution. For example, a client defined in `clients/my_openai.yaml` uses `MY_OPENAI_API_KEY`. If the filename is just the provider type (e.g., `openai.yaml`), it defaults to `OPENAI_API_KEY`. Hyphens are **not** converted to underscores, so a stem with a hyphen produces a hyphen in the prefix (e.g., `clients/my-openai.yaml` → `MY-OPENAI_API_KEY`); prefer underscores in filenames if you intend to use env var overrides. Any `name` field in the file is ignored.

---

## Model Definitions & Pricing

Clients can override model defaults or supply custom model entries using the `models` list field in client configuration files. Default model metadata and prices are loaded from Harnx's built-in model catalog (auto-generated from LiteLLM).

### Choosing a Model Catalog

`model_catalog` names the catalog block a client inherits, by provider name. It
works for any client type and is independent of what the file is called:

```yaml
type: openai-compatible
model_catalog: bedrock
api_base: https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1
```

Leave it out and the filename decides instead. A client inherits the block
matching its own `type`; `codex` borrows OpenAI's; and an `openai-compatible`
client matches a provider whose name its filename stem starts with, so
`clients/groq.yaml` inherits Groq. That fallback predates `model_catalog` and
stays for compatibility, but it makes the filename load-bearing in ways that
are easy to trip over — `deepseek-proxy.yaml` inherits DeepSeek whether or not
you meant it to, and `aws-prod.yaml` inherits nothing at all. Prefer naming the
catalog.

Naming a catalog that does not exist logs a warning and inherits nothing, so a
typo shows up rather than silently falling back to the filename. Your own
`models:` entries still apply either way.

### Model Configuration Fields

| Field | Type | Description |
|-------|------|-------------|
| `name` | string | **Required.** Model name or deployment identifier. |
| `real_name` | string | Optional actual API model identifier passed to the backend provider. |
| `type` | string | Model category (`chat` or `embedding`). Defaults to `chat`. |
| `max_input_tokens` | integer | Maximum context/input token capacity. |
| `max_output_tokens` | integer | Maximum completion/output token capacity. |
| `input_price` | float | USD price per 1,000,000 uncached input tokens. |
| `output_price` | float | USD price per 1,000,000 output tokens. |
| `cache_read_price` | float | USD price per 1,000,000 cache-read input tokens (optional; auto-generated from LiteLLM base rates; tiered rates are unrepresented). |
| `cache_write_price` | float | USD price per 1,000,000 cache-write/creation input tokens (optional; auto-generated from LiteLLM base rates; tiered rates are unrepresented). |
| `cache_accounting` | string | Cache token accounting mode (`subset` or `disjoint`; default `subset`). |
| `supports_vision` | boolean | Whether the model supports vision/image inputs. |
| `supports_tool_use` | boolean | Whether the model supports tool calls. |

### Cache Accounting (`cache_accounting`)

The `cache_accounting` field controls how input token counts from API responses are normalized into OpenTelemetry-subset token counts:

- `subset` (**default**): The API's reported `input_tokens` already includes all cache tokens (`input_tokens >= cache_read + cache_write`). Uncached input tokens are computed as `input_tokens - cache_read - cache_write`.
- `disjoint`: The API's reported `input_tokens` excludes cache tokens. Total input tokens are computed as `input_tokens + cache_read + cache_write`.

#### Usage and Proxy Guidance

- **Native Providers**: Native `claude`, `bedrock`, and `vertexai` clients normalize usage automatically. You do **not** need to set `cache_accounting` for native client definitions.
- **Proxies (`openai` / `openai-compatible`)**: The `cache_accounting` flag exists for `openai` or `openai-compatible` client configurations pointing at an intermediary proxy (such as LiteLLM or agentgateway) fronting a different provider backend.
- **Default is Correct for Standard Proxies**: LiteLLM and agentgateway already normalize token usage to subset accounting by default, so the default `subset` setting is correct for almost all proxy setups.
- **When to set `disjoint`**: Set `cache_accounting: disjoint` **only** for a passthrough or legacy proxy that forwards a backend's cache-excluding input token count (where input tokens do not already include cache tokens).
- **Misconfiguration Warning**: Setting `disjoint` when the proxy is actually `subset` silently **overcharges** by adding cache tokens to total input twice (this is not auto-detectable). Conversely, if `subset` is configured but the API returns `input_tokens < cache_read + cache_write`, Harnx logs a one-time warning per model and clamps uncached input tokens to zero.
- **Field Name Aliases**: OpenAI-family parsers automatically handle common response field aliases, including OpenAI `cache_write_tokens`, LiteLLM `cache_creation_tokens`, and top-level `cache_read_input_tokens`/`cache_creation_input_tokens`. Non-standard field layouts are a documented limitation.

#### Example: Proxy Model with Cache Pricing and Disjoint Accounting

```yaml
type: openai-compatible
api_base: "https://proxy.example.com/v1"
api_key: "..."
models:
  - name: "custom-passthrough-claude"
    max_input_tokens: 200000
    max_output_tokens: 8192
    input_price: 3.0
    output_price: 15.0
    cache_read_price: 0.30
    cache_write_price: 3.75
    cache_accounting: disjoint
```

---

## OpenAI

Standard OpenAI API integration.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_key` | Your OpenAI API key. | `OPENAI_API_KEY` |
| `api_base` | Custom API base URL. | `OPENAI_API_BASE` |
| `organization_id` | OpenAI Organization ID. | Config file only (no env var override). |
| `responses_instructions` | Reusable guidance placement: `developer` or `top_level`. Omit for automatic compatibility defaults described below. Applies only to Responses requests. | Config file only. |

**Example:**
```yaml
type: openai
api_key: "sk-..."
```

### Reusable Responses instructions and caching

For GPT-6.2 and later GPT versions on `https://api.openai.com/v1`, Harnx
places the leading system prompt once, as the first `developer` message in
`input`. OpenAI documents that top-level `instructions` on these models are
appended after input and billed as uncached tokens; developer input makes
reusable guidance eligible for caching. See
[OpenAI prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching).
The selection uses `real_name`, so model aliases retain this behavior.

Earlier models, unrecognized model names, and custom `api_base` URLs retain
top-level `instructions`. A third-party Responses implementation may impose
different requirements even when it exposes an OpenAI model name. After
verifying that backend, opt in with `responses_instructions: developer`, or
force legacy behavior with `responses_instructions: top_level`. These settings
do not change Chat Completions requests. Request patches run afterward; a
patch that writes `instructions` can still add uncached guidance or duplicate
the prompt.

Cache eligibility does not guarantee a hit or establish savings. Stable
prefixes, provider cache policy and usage counters still matter. The bounded
`cargo run -p harnx-client --example probe_responses_cache -- openai` experiment
compares three fixed-history requests per placement on `gpt-6.2-sol`, using
`OPENAI_API_KEY`. It reports input, cache-read, cache-write and output tokens
normalized by the client, and checks developer priority against a conflicting
user request. Zero normalized cache writes can mean the backend omitted that
counter. It makes six billable requests, with no tools or stored sessions,
and rejects custom API base overrides so the backend comparison stays explicit.

Controlled check on 2026-11-29: the example used the same guidance (160 numbered
reference records), `gpt-6.2-sol`, low reasoning effort, and three identical
histories per placement. Each history appended fixed `CACHE_OK` assistant
messages and numbered user requests. All responses were `CACHE_OK`, including
when the user requested a conflicting answer. The values below are the client’s
normalized counters for turns 0 / 1 / 2; output was 6 tokens on every request.

| Backend | Placement | Input tokens | Cache reads | Cache writes |
|---------|-----------|--------------|-------------|--------------|
| OpenAI API | Full top-level instructions | 3251 / 3271 / 3291 | 0 / 0 / 0 | 0 / 0 / 0 |
| OpenAI API | First developer input; no top-level instructions | 3251 / 3271 / 3291 | 0 / 3248 / 3268 | 3248 / 20 / 20 |
| Codex subscription | Full top-level instructions | 3251 / 3271 / 3291 | 0 / 0 / 0 | 0 / 0 / 0 |
| Codex subscription | First developer input; constant top-level fallback | 3261 / 3281 / 3301 | 0 / 0 / 0 | 0 / 0 / 0 |

The public API experiment demonstrated cache reuse after moving the guidance.
Codex accepted the new shape and preserved guidance priority, but its counters
showed no cache reuse in this check. Subscription caching behavior and billing
cannot be inferred from the public API results. These short runs do not isolate
historical dollar impact or guarantee the same hit rate on another workload.

---

## Codex (ChatGPT subscription)

Authenticate with an existing ChatGPT Pro/Plus/Team subscription instead of a metered OpenAI API key. Requests go to OpenAI's Codex backend using the Responses API.

### Setup

1. Install the official `codex` CLI (OpenAI's Codex command-line tool).
2. Run `codex login` and complete the browser sign-in. This writes credentials to `~/.codex/auth.json`.
3. Create `clients/codex.yaml` with `type: codex` (see example below).
4. Select a model with the client prefix, e.g. `codex:gpt-6.2-sol`.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `auth_file` | Path to the Codex CLI auth file. Defaults to `~/.codex/auth.json`. | `CODEX_AUTH_FILE` |
| `api_base` | Override the Codex backend base URL (advanced/testing). Must be `https://` — harnx rejects a non-HTTPS `api_base` so the subscription token isn't sent over plaintext. Defaults to `https://chatgpt.com/backend-api/codex`. | `CODEX_API_BASE` |
| `responses_instructions` | `developer` or `top_level`; omitted uses model and endpoint compatibility defaults. | Config file only. |

**Example:**
```yaml
type: codex
```

The `codex` client reuses OpenAI's built-in model catalog, so you don't need a
`models` list — updating harnx keeps the model list (context sizes, capabilities,
the Responses API endpoint) current automatically. Select a model with the client
prefix, e.g. `codex:gpt-6.2-sol`. Add a `models` list only to override metadata
or to declare a model the catalog doesn't ship yet (`gpt-7-preview` here is a
placeholder for one):

```yaml
type: codex
models:
  - name: gpt-7-preview
    max_input_tokens: 922000
    max_output_tokens: 128000
    supports_vision: true
    supports_tool_use: true
    endpoint: responses
```

**How Auth Works:**
harnx reads the OAuth access token from the configured auth file — `auth_file` (or `CODEX_AUTH_FILE`) when set, otherwise `~/.codex/auth.json` — and refreshes it automatically against OpenAI's token endpoint when it expires, so no API key is needed. Refreshed tokens are held in memory only; harnx does not modify the auth file (so it won't interfere with the `codex` CLI).

**Notes and Limitations:**
- Only Responses-API models offered by your subscription work here (e.g. `gpt-6.2-sol`, `gpt-6-luna`).
- Server-side conversation storage is disabled (`store: false`).
- GPT-6.2 and later GPT versions on the default subscription endpoint receive
  reusable guidance in the first developer input message and a small constant
  top-level `instructions` value (`You are a helpful assistant.`), because this
  backend requires nonempty instructions. The full prompt is not duplicated.
  See the measured subscription caching limitation above. Earlier models and custom endpoints keep
  top-level guidance unless `responses_instructions` overrides it. Use
  `cargo run -p harnx-client --example probe_responses_cache -- codex` for the
  same six-request experiment with the normal Codex auth file.
- This uses the same first-party client path as the Codex CLI and depends on endpoints OpenAI hasn't published as a stable public API; treat it as best-effort for personal subscription use, and make sure your usage complies with OpenAI's terms.
- If you see authentication errors, re-run `codex login` to refresh your saved credentials.

**Streaming diagnostics:** Codex can return a successful SSE response without a
`Content-Type` header. Harnx accepts a missing or empty header specifically for
Codex, but still requires `response.completed`; an empty or interrupted stream
is not a successful completion. An explicitly different content type remains an
error, and other providers still require `text/event-stream`.

Retry warnings include the underlying request error, not just the client/model
wrapper. Debug logs record HTTP status, content type, and retry hints for rejected
SSE responses. Content-type errors omit the response body because it can contain
an entire completion, including prompts and encrypted reasoning.

---

## Claude (Anthropic)

Integration for Anthropic's Claude models.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_key` | Your Anthropic API key. | `CLAUDE_API_KEY` |
| `api_base` | Custom API base URL. | `CLAUDE_API_BASE` |

**Example:**
```yaml
type: claude
api_key: "sk-ant-..."
```

---

## Gemini (Google)

Integration for Google Gemini models via the Google AI Studio API.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_key` | Your Gemini API key. | `GEMINI_API_KEY` |
| `api_base` | Custom API base URL. | `GEMINI_API_BASE` |

**Example:**
```yaml
type: gemini
api_key: "..."
```

---

## AWS Bedrock

Access models hosted on AWS Bedrock.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `region` | **Required.** AWS Region (e.g., `us-east-1`). | `BEDROCK_REGION` |
| `access_key_id` | AWS Access Key ID. | `BEDROCK_ACCESS_KEY_ID` |
| `secret_access_key` | AWS Secret Access Key. | `BEDROCK_SECRET_ACCESS_KEY` |
| `session_token` | AWS Session Token. | `BEDROCK_SESSION_TOKEN` |
| `profile` | AWS Profile name. Pin a specific `~/.aws/config` profile. | Use `AWS_PROFILE` env var (standard AWS convention) or set `profile` in config. |

**Special Behavior:** Credentials are optional. If omitted, `harnx` uses the standard AWS credential provider chain (`AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` env vars, `AWS_PROFILE`, `~/.aws/config`, IAM roles, EC2 instance profiles, SSO, etc.).

**Example:**
```yaml
type: bedrock
region: us-east-1
```

---

## Vertex AI (Google Cloud)

Access models on Google Cloud Vertex AI.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `project_id` | **Required.** Google Cloud Project ID. | `VERTEXAI_PROJECT_ID` |
| `location` | **Required.** Google Cloud Location. | `VERTEXAI_LOCATION` |
| `adc_file` | Path to a service account JSON file. | Config file only (no env var override). |

**Special Behavior:** Uses Google Application Default Credentials (ADC). `adc_file` can be used to override the default ADC path.

**Example:**
```yaml
type: vertexai
project_id: "my-project"
location: "us-central1"
```

---

## Azure OpenAI

Integration for Azure-hosted OpenAI deployments.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_base` | **Required.** Format: `https://{RESOURCE}.openai.azure.com` | `AZURE_OPENAI_API_BASE` ¹ |
| `api_key` | **Required.** Your Azure OpenAI API key. | `AZURE_OPENAI_API_KEY` ¹ |

**Special Behavior:** Models must be listed manually in the `models` field, with `name` matching the Azure deployment name.

> ¹ The env var prefix is derived from the filename stem. To ensure env var names are shell-safe (no hyphens), name your configuration file `azure_openai.yaml` (with an underscore). This results in env vars like `AZURE_OPENAI_API_KEY`.

**Example:**
```yaml
type: azure-openai
api_base: "https://my-resource.openai.azure.com"
api_key: "..."
models:
  - name: "gpt-6.2-sol-deployment"
    type: chat
```

---

## Cohere

Integration for Cohere models.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_key` | Your Cohere API key. | `COHERE_API_KEY` |
| `api_base` | Custom API base URL. | `COHERE_API_BASE` |

**Example:**
```yaml
type: cohere
api_key: "..."
```

---

## OpenAI Compatible

Used for any provider that implements the OpenAI API specification.

| Field | Description | Env Var Override |
|-------|-------------|------------------|
| `api_base` | **Required.** The base URL of the API. | `{NAME}_API_BASE` |
| `api_key` | API key. | `{NAME}_API_KEY` |

**Example:**
```yaml
type: openai-compatible
api_base: "https://api.example.com/v1"
api_key: "..."
```

---

## Ollama

Ollama provides a local OpenAI-compatible API.

**Example:**
```yaml
type: openai-compatible
api_base: "http://localhost:11434/v1"
```

### Named Shortcuts

The following providers have pre-configured `api_base` URLs. Use `type: openai-compatible` and name the configuration file one of the names below (e.g., `clients/groq.yaml`), and harnx will fill in the correct `api_base` automatically (you can still override it explicitly). The env var prefix for the API key is the filename stem uppercased.

| Name | API Base URL | Env Var Prefix |
|------|--------------|----------------|
| `ai21` | `https://api.ai21.com/studio/v1` | `AI21` |
| `cloudflare` | `https://api.cloudflare.com/client/v4/accounts/{ACCOUNT_ID}/ai/v1` ² | `CLOUDFLARE` |
| `deepinfra` | `https://api.deepinfra.com/v1/openai` | `DEEPINFRA` |
| `deepseek` | `https://api.deepseek.com` | `DEEPSEEK` |
| `ernie` | `https://qianfan.baidubce.com/v2` | `ERNIE` |
| `github` | `https://models.inference.ai.azure.com` | `GITHUB` |
| `groq` | `https://api.groq.com/openai/v1` | `GROQ` |
| `hunyuan` | `https://api.hunyuan.cloud.tencent.com/v1` | `HUNYUAN` |
| `jina` | `https://api.jina.ai/v1` | `JINA` |
| `minimax` | `https://api.minimax.chat/v1` | `MINIMAX` |
| `mistral` | `https://api.mistral.ai/v1` | `MISTRAL` |
| `moonshot` | `https://api.moonshot.cn/v1` | `MOONSHOT` |
| `openrouter` | `https://openrouter.ai/api/v1` | `OPENROUTER` |
| `perplexity` | `https://api.perplexity.ai` | `PERPLEXITY` |
| `qianwen` | `https://dashscope.aliyuncs.com/compatible-mode/v1` | `QIANWEN` |
| `voyageai` | `https://api.voyageai.com/v1` | `VOYAGEAI` |
| `xai` | `https://api.x.ai/v1` | `XAI` |
| `zhipuai` | `https://open.bigmodel.cn/api/paas/v4` | `ZHIPUAI` |

**Example (using `type: openai-compatible` with the filename `groq.yaml`):**
```yaml
type: openai-compatible
api_base: https://api.groq.com/openai/v1
# api_key: "..."   # or set GROQ_API_KEY
```

> **Note:** The shorthand names (e.g., `groq`, `deepseek`, `xai`) must be used as the **filename** (e.g., `groq.yaml`), not the `type` field. The `type` must always be `openai-compatible`. The `api_base` is pre-configured by harnx when the filename stem matches a known provider, so you can omit it if using a standard provider name. This lookup is separate from the model catalog: set `api_base` to opt out of it, and `model_catalog` to choose models independently of the filename.
>
> ² Cloudflare's URL contains a literal `{ACCOUNT_ID}` placeholder. You must supply the correct URL explicitly via `api_base` in your config file — the placeholder is not substituted automatically.
