# Package model policy

Reviewed 2026-11-22, after the releases of Fable 5.2 (November 9), Gemini 4
Carbon, Hydrogen and Neon (November 10 to 18) and GPT-6.2 Astra and Sol
(November 17). Earlier selections followed issues #1765, #1514 and #2025.
The implementer ladder, the compactor order, the Erato and Iris Bedrock
fallbacks, and the chains of the agents that started on GLM 5.3 were revised
on 2026-11-29.
This policy covers Pantheon and the standalone coding package. It is a selection
based on provider documentation and the agents' responsibilities, not a measured
Harnx performance benchmark.

## Selection rationale

- Oracle and Plato prioritize reasoning quality: GPT-6.2 Astra at maximum
  effort, with Fable 5.2 at maximum effort as the Claude alternative. Each
  replaces its predecessor at a 20% lower price.
- Sisyphus, Daedalus, and Atlas prioritize orchestration quality with Opus 5.5,
  which Anthropic still recommends for most workloads. Atlas tries Sol 6.2
  before Gemini 4 Neon to preserve orchestration quality when Opus is
  unavailable. Metis, whose directives steer every Daedalus plan, shares
  Daedalus's chain, and so do the architecture and reliability reviewers,
  Urania and Nemesis.
- Hermes, Arachne, Hephaestus and Plato are general implementers with the same
  tools, on a ladder of model strength and cost. Each provider's slot is one
  step above the previous agent's:

  | Agent | Claude | Codex / OpenAI | Gemini | Bedrock |
  |-------|--------|----------------|--------|---------|
  | `hermes` | Haiku 5.5 | Luna | Hydrogen | Luna |
  | `arachne` | Sonnet 5.5 | Sol 6.2 | Hydrogen | GLM 5.3 |
  | `hephaestus` | Opus 5.5 | Sol 6.2 at high effort | Neon | Kimi K3 |
  | `plato` | Fable 5.2 at max effort | Astra 6.2 at max effort | Carbon | Kimi K3 |

  Hephaestus is the default, on Opus 5.5 at its default effort. Arachne takes
  well-specified work on Sonnet 5.5, and replaces Athena, whose prompt described
  a last-resort agent while its GLM 5.3 chain was the mid tier. Hestia shared
  Hermes's Luna chain and tools; its maintenance work now goes to Hermes or
  Arachne by difficulty. Gemini has no tool-capable tier below Hydrogen, and
  Bedrock none above Kimi K3, so two agents share a model in those columns.
- General Gemini workers move from 3.8 Flash to Gemini 4 Hydrogen, which Google
  names as the upgrade from 3.8 Flash and recommends for routine code edits and
  parallel worker subagents. Hydrogen costs twice 3.8 Flash's introductory
  price until that price ends on December 31, 2026, and the same afterwards.
- Security/privacy review, plan review, and investigation use GPT-6.2 Sol, which
  replaces Sol 6.1 at the same price. Writing, visual work, and research agents
  (Erato, Iris, Librarian, Mnemosyne, Peitho and Pytheas) start on Gemini 4
  Hydrogen and keep Terra 6.1 as their OpenAI-family alternative, since OpenAI
  has released no newer Terra. Mnemosyne joined them from GLM 5.3 because its
  work is writing documentation. Tyche, which writes deployment checklists,
  starts on Hydrogen with the other Gemini reviewers, and Opis reviews
  performance on Sol 6.2. Rhadamanthus is the one agent that starts on GLM
  5.3, so the three Judges run on three model families: Minos on Gemini,
  Aeacus on GPT and Rhadamanthus on GLM. The package first shipped with GLM 5
  standing in for Claude on ten agents; the others have since moved to the
  models their work calls for.
- The reasoning-heavy agents take Kimi K3 as their Bedrock fallback: Oracle,
  Plato, Hephaestus, Daedalus, Sisyphus, Metis, Nemesis, Urania, Melpomene,
  Momus, Opis, Polyhymnia and Zosimus. Its vision support complements the
  text-only GLM 5.3 choice. Both have 1M context and 128K output. Erato and
  Iris also fall back to Kimi K3, because they read screenshots and GLM 5.3
  can't take images. Mid-tier agents use GLM 5.3 as their last fallback, at
  high effort rather than the API default max. Kimi remains the
  reasoning-heavy alternative at a higher token price.
  Kimi K3.1 Pro (Highspeed) reached Bedrock on November 4, 2026. Its input and
  output cost a third more than K3's and its cache reads a third less, so a
  long session costs about the same on either. It answers faster, which a
  last-position fallback doesn't need, and has a smaller context window
  (868,928 tokens), so these chains keep K3.
- Oracle and Plato fall back to Gemini 4 Carbon, which Google describes as its
  strongest reasoning model. The other reasoning-heavy agents and Atlas use
  Gemini 4 Neon, which Google recommends for multi-file refactoring and
  repository-wide debugging while an agent waits on the answer. Both replace
  Argon: Google's model selection guide doesn't list it, and its price
  doubles to $4 / $20 on December 1, 2026. Compactors retain 3.5 Flash-Lite as
  a fallback. Carbon thinks at medium by default; Neon and Hydrogen at high.
- Minos, the Judge that checks the evidence behind every Muse finding, starts
  on Gemini 4 Neon rather than Hydrogen. It ran on Argon from 2026-11-09 until
  this review. The catalog defines no Gemini effort variants, so Minos runs at
  Neon's default.
- Hermes uses Luna for small fixes and mechanical chores. It tries direct
  MiniMax M3.1 Flash at low effort after both Luna routes. Its Claude fallback
  is Haiku 5.5 and its Bedrock fallback is Luna, which replaces MiniMax M2.5:
  that model stops at 8K output tokens, can't take images, and has no cache
  pricing on Bedrock.
- All nine compactors prefer Luna: through Codex, then the OpenAI API, then
  Bedrock, with Gemini 3.5 Flash-Lite and Haiku 5.5 as fallbacks. Bedrock Luna
  comes before the other two because it is the same model, Flash-Lite kept
  fewer identifiers in the spot check below, and Haiku 5.5 costs five times its
  base price once a prompt passes 100K tokens, as compaction input usually
  does. Bedrock Luna removes GLM 4.7 Flash's 4K output ceiling. Haiku's 1M
  context window removes the earlier need for Sonnet. A synthetic retention
  spot check supports the switch; representative long-session evaluation
  remains useful.

## Ordered chains

Each row lists the primary model followed by its fallbacks. Every agent has
Gemini, Claude, Codex, OpenAI API, and non-Anthropic Bedrock coverage.
Codex immediately precedes the same OpenAI model and reasoning setting.

| Agents | Primary → fallbacks |
|--------|---------------------|
| `coder`, `aristarchus`, `arachne` | `claude:claude-sonnet-5-5` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `gemini:gemini-4-hydrogen` → `bedrock:us.zai.glm-5.3` |
| All nine `compact-*` agents (including coding) | `codex:gpt-6-luna` → `openai:gpt-6-luna` → `bedrock:us.openai.gpt-6-luna` → `gemini:gemini-3.5-flash-lite` → `claude:claude-haiku-5-5` |
| `aeacus` | `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `gemini:gemini-4-hydrogen` → `claude:claude-sonnet-5-5` → `bedrock:us.zai.glm-5.3` |
| `apollo`, `argus`, `calliope`, `clio`, `euterpe`, `terpsichore`, `thalia`, `tyche` | `gemini:gemini-4-hydrogen` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `claude:claude-sonnet-5-5` → `bedrock:us.zai.glm-5.3` |
| `minos` | `gemini:gemini-4-neon` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `claude:claude-sonnet-5-5` → `bedrock:us.zai.glm-5.3` |
| `laocoon` | `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `gemini:gemini-4-neon` → `claude:claude-opus-5-5:xhigh` → `bedrock:us.moonshotai.kimi-k3` |
| `rhadamanthus` | `bedrock:us.zai.glm-5.3` → `gemini:gemini-4-hydrogen` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `claude:claude-sonnet-5-5` |
| `atlas` | `claude:claude-opus-5-5` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `gemini:gemini-4-neon` → `bedrock:us.zai.glm-5.3` |
| `daedalus`, `metis`, `nemesis`, `sisyphus`, `urania` | `claude:claude-opus-5-5` → `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `gemini:gemini-4-neon` → `bedrock:us.moonshotai.kimi-k3` |
| `librarian`, `mnemosyne`, `peitho`, `pytheas` | `gemini:gemini-4-hydrogen` → `codex:gpt-6.1-terra` → `openai:gpt-6.1-terra` → `claude:claude-sonnet-5-5` → `bedrock:us.zai.glm-5.3` |
| `erato`, `iris` | `gemini:gemini-4-hydrogen` → `codex:gpt-6.1-terra` → `openai:gpt-6.1-terra` → `claude:claude-sonnet-5-5` → `bedrock:us.moonshotai.kimi-k3` |
| `hephaestus` | `claude:claude-opus-5-5` → `codex:gpt-6.2-sol:high` → `openai:gpt-6.2-sol:high` → `gemini:gemini-4-neon` → `bedrock:us.moonshotai.kimi-k3` |
| `hermes` | `codex:gpt-6-luna` → `openai:gpt-6-luna` → `minimax:MiniMax-M3.1-Flash` → `gemini:gemini-4-hydrogen` → `claude:claude-haiku-5-5` → `bedrock:us.openai.gpt-6-luna` |
| `melpomene`, `momus`, `opis`, `polyhymnia`, `zosimus` | `codex:gpt-6.2-sol` → `openai:gpt-6.2-sol` → `claude:claude-sonnet-5-5` → `gemini:gemini-4-neon` → `bedrock:us.moonshotai.kimi-k3` |
| `oracle`, `plato` | `codex:gpt-6.2-astra:max` → `openai:gpt-6.2-astra:max` → `claude:claude-fable-5-2:max` → `gemini:gemini-4-carbon` → `bedrock:us.moonshotai.kimi-k3` |

## Cost and provider evidence

Indicative standard input/output USD per million text tokens, checked on the
review date. These API prices are not subscription usage prices; actual task
cost also depends on reasoning tokens, caching, retries, and tool turns.

| Model | Input / output | Selection source |
|-------|----------------|------------------|
| GPT-6.2 Astra | $8 / $40 | [OpenAI model specifications](https://developers.openai.com/api/docs/models/gpt-6.2-astra) |
| GPT-6.2 Sol / GPT-6 Luna | $2 / $10; $0.10 / $0.50 | [OpenAI model catalog](https://developers.openai.com/api/docs/models) |
| GPT-6.1 Terra | $1 / $5 | [OpenAI model catalog](https://developers.openai.com/api/docs/models) |
| Claude Opus 5.5 | $4 / $20 | [Claude model comparison](https://platform.claude.com/docs/en/about-claude/models/overview) |
| Fable 5.2 / Sonnet 5.5 | $8 / $40; $2 / $10 | [Fable 5.2 overview](https://platform.claude.com/docs/en/models/fable-5-2/overview) |
| Haiku 5.5 | $0.10 / $0.50 up to 100K prompt tokens; $0.50 / $2.50 above 100K | [Haiku specifications](https://platform.claude.com/docs/en/models/haiku-5-5/overview) |
| Gemini 4 Hydrogen | $1.50 / $7.50 | [Gemini pricing](https://ai.google.dev/gemini-api/docs/pricing) |
| Gemini 4 Neon | $3 / $15 | [Gemini pricing](https://ai.google.dev/gemini-api/docs/pricing) |
| Gemini 4 Carbon | $2 / $10 introductory; $4 / $20 from December 1, 2026 | [Gemini pricing](https://ai.google.dev/gemini-api/docs/pricing) |
| Bedrock Kimi K3 | $3.30 / $16.50 (US CRIS; $0.33 cache read) | [AWS pricing](https://aws.amazon.com/bedrock/pricing/) |
| Bedrock GLM 5.3 | $1.848 / $5.808 ($0.34 cache read) | [AWS pricing](https://aws.amazon.com/bedrock/pricing/) |
| Bedrock Luna | $0.11 / $0.55 up to 272K input tokens; $0.22 / $0.825 above 272K | [AWS model card](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-openai-gpt-6-luna.html) |
| Direct GLM 5.3 | $1.40 / $4.40 | [Z.AI pricing](https://docs.z.ai/guides/overview/pricing) |
| Direct MiniMax M3.1 Flash | $0.15 / $0.60 | [MiniMax pricing](https://platform.minimax.io/docs/pricing/overview) |

Carbon's introductory price ends November 30, 2026; check the shared catalog
price after the weekly refresh that follows. Hydrogen and Neon have no announced
price change. GPT-6.2 requests with more than 272K input tokens cost more:
$16 / $60 for Astra and $4 / $15 for Sol. The catalog records only the standard
rate. Bedrock prices above are for `us-east-1`; other regions differ.

List prices alone misjudge an agent's cost, because most of its input is read
from the provider's prompt cache and the providers cache differently. Fourteen
days of one developer's Pantheon sessions to 2026-11-29 (16B input tokens,
priced at the rates above) came to these all-in costs per million input tokens:

| Route | Input read from cache | Cost per million input tokens |
|-------|-----------------------|-------------------------------|
| Gemini 4 Hydrogen | 91–95% | $0.18–0.23 |
| Bedrock GLM 5.3 | 94–98% | $0.39–0.52 |
| Claude Sonnet 5.5 | 84%, plus 7% cache writes | $0.49 |
| Gemini 4 Neon | 88% | $0.59 |
| GPT-6.2 Sol | 73–78% | $0.58–0.72 |
| Claude Opus 5.5 | 88%, plus 7% cache writes | $0.71 |

GLM 5.3's cache reads cost $0.34 per million on Bedrock, 3.4 times Sonnet
5.5's, but Bedrock caches implicitly and keeps entries for 30 minutes, so
little of its input is billed at the full rate. Harnx doesn't record which
model served each call, so the figures attribute an agent's usage to its
primary model. Measure cache rates before moving an agent to cut cost.

[Codex's model guidance](https://developers.openai.com/codex/models/) lists
GPT-6.2 Astra and Sol, GPT-6.1 Terra and GPT-6 Luna and describes their workload
tradeoffs. Availability varies with the account, plan, and rollout. Google's
[model selection guide](https://aistudio.google.com/docs/choosing-a-model) says
when to choose Hydrogen, Neon or Carbon, and the
[Gemini model list](https://ai.google.dev/gemini-api/docs/models) retains
3.5 Flash-Lite as the small, inexpensive tier.
AWS documents [Kimi K3](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-moonshot-ai-kimi-k3.html),
[Kimi K3.1 Pro (Highspeed)](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-moonshot-ai-kimi-k3-1-highspeed.html),
[GLM 5.3](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-zai-glm-5-3.html)
and [GLM 4.7 Flash](https://docs.aws.amazon.com/bedrock/latest/userguide/model-card-zai-glm-4-7-flash.html)
for its Chat Completions endpoint. A newer upstream model name is not sufficient
evidence of Bedrock availability.

## Credentials and limits

Run `codex login` for subscription access, or configure any one of
`OPENAI_API_KEY`, `CLAUDE_API_KEY`, `GEMINI_API_KEY`, or `BEDROCK_API_KEY`.
Package clients use those unqualified environment names. Codex reads
`~/.codex/auth.json`; a package patch can override its `auth_file`.
Bedrock uses an API key (bearer token) and defaults to `us-east-1`.

The runtime attempts the chain in order. Authentication errors and exhausted
retries move to the next model and apply a cooldown. Specific model-unavailable
diagnostics (including OpenAI `model_not_found`, Z.AI unknown-model/plan-access
codes, and model-specific Anthropic/Google not-found responses) skip retries.
Generic HTTP 400/404 request errors still stop the turn. This is not an account
entitlement discovery service: unrecognized provider diagnostics remain errors.
Missing required client settings and local Codex credentials are typed access
failures too, so they skip retries and preserve an earlier overflow for recovery.

Fable 5.2 rejects a request that identifies itself as a Claude Code release
older than 2.1.290. The API answers HTTP 400 with `Claude Code 2.1.280 does not
support this model; version 2.1.290 or newer is required`. This affects only a
`claude` client whose own patches send Claude Code's `user-agent` and
`x-anthropic-billing-header`; raise the version in both. The shipped
`clients/claude.yaml` uses `CLAUDE_API_KEY`, sends neither header and is
unaffected. Because the error is a generic 400, it stops Oracle's or Plato's
turn at the Fable fallback instead of moving on to Gemini 4 Carbon.

Request preparation rejects text-only models when images are present, including
images from tool results, before message patching can strip them. A conservative
input-size check includes tool schemas and image allowances. Incompatible models
and provider-reported context overflow move to the next fallback for this request
without a cooldown. If none succeeds, overflow remains available to the existing
forced-compaction recovery. The estimate is not an exact provider tokenizer.

Kimi K3 and GLM 5.3 have 1M context; GLM is text-only. Kimi K3, GLM 5.3 and
Bedrock Luna use cross-Region inference, hence their `us.` prefixes. GLM 5.3 access is limited to eligible AWS customers.

### Optional direct providers

Hermes's MiniMax fallback uses `https://api.minimax.io/v1` and `MINIMAX_API_KEY`.
M3.1 Flash always reasons; the catalog explicitly selects low effort and
`max_completion_tokens`. Harnx preserves the thinking and text accompanying tool
calls when continuing MiniMax or GLM Chat Completions conversations. See the
[MiniMax compatibility requirements](https://platform.minimax.io/docs/api-reference/text-openai-api).
The catalog uses the recommended 131,072 output ceiling and reserves that space
inside its 1M context, leaving 868,928 input tokens.

Direct GLM 5.3 is optional and costs about 24% less than the US Bedrock route at
these rates. Set `ZAI_API_KEY`, then copy the package's
[`zai.patch.example.yaml`](zai.patch.example.yaml) to
`~/.config/harnx/packages/pantheon.patch.yaml`, or use the
[coding example](../coding/zai.patch.example.yaml) for `coding.patch.yaml`.
Merge its `agents` entry into an existing patch instead of overwriting your
other overrides. The patch inserts direct Z.AI immediately before every existing
Bedrock GLM 5.3 slot, including primary slots, while retaining Bedrock afterward.
The `zai` client has its own international catalog, separate from `zhipuai`.
That catalog is curated and currently preserved verbatim by the LiteLLM refresh;
check international Z.AI prices manually when maintaining it.

The default Z.AI endpoint is the pay-as-you-go Chat Completions route,
`https://api.z.ai/api/paas/v4`. For Coding Plan keys, override that package
client's `api_base` to `https://api.z.ai/api/coding/paas/v4`. GLM 5.3 requires
thinking enabled; the shared catalog selects high effort. Account history can
restrict which API protocols are available, so these clients use Chat
Completions. See the [GLM 5.3 protocol guide](https://docs.z.ai/guides/llm/glm-5.3).

Each Gemini 4 model shares a 1,048,576-token window across input, thinking and
output. The catalog reserves 65,536 tokens for output, leaving 983,040 input
tokens. The native Gemini client uses `streamGenerateContent` for streaming and
`generateContent` otherwise. Carbon and Argon patches cap output at 65,536 or
32,768 respectively; Hydrogen and Neon patches cap it at 65,536 for both. All
preserve lower requested limits. Harnx does not implement long-decode
continuation. See the [GenerateContent limits](https://ai.google.dev/gemini-api/docs/generate-content/long-decode).

## Maintaining the defaults

Codex requires `stream: true` on the wire even for non-streaming callers.
The Codex client buffers the terminal `response.completed` or `response.incomplete` object and uses the
normal Responses extractor to return text, reasoning, tool signatures, IDs and
usage without emitting early chunk events. Preserve this path when changing
compaction or title generation; forwarding `stream: false` returns HTTP 400.
An incomplete response stopped by `content_filter` is an error; an output-token
limit can still return its partial output and usage.

MiniMax and GLM Chat Completions continuations replay the thought and text from
the generation that issued each tool call. Merged non-session tool rounds retain
their original boundaries in `MessageContentToolCalls.rounds`; aggregate reasoning
must not be copied onto every assistant message. Legacy merged messages lacking
those boundaries cannot reconstruct the original reasoning association.

Keep model limits, prices, capabilities, and request patches in
`crates/harnx/models.yaml`. Package clients inherit them; do not duplicate
`models:` blocks just to select an agent's model. Each package client names its
catalog with `model_catalog:`, so inheritance no longer depends on what the
file is called.

Update `scripts/model_variants.py` when adding generated reasoning aliases or
request-specific limits. A model the weekly refresh adds gets neither until it
is named there: GPT-6.2 arrived with only the reasoning-summary patch, and
Gemini 4 Carbon with the whole shared window as its output limit, so check a
new model's catalog entry before selecting it. The Gemini 4 input reserve, REST output caps and
sampling cleanup are reapplied during refresh. GLM 5.3's high-effort patch selects the
Chat Completions or Converse field shape without discarding other fields.
Astra 6.2, Sol 6.2 and Terra 6.1 need Responses for tool use. Terra 6.1 request
patches also remove sampling parameters when reasoning is active. Gemini call
IDs must survive parsing and appear on both the replayed call and its response.
Fable 5.2 and Haiku 5.5 need adaptive thinking and an explicit output limit.
Their Claude and Vertex patches request summarized thinking and the binding-controls beta so the API drops thinking
invalidated by dynamic prompts or compaction instead of rejecting the turn.
Vertex accepts the same comma-separated `anthropic-beta` header; preserve other
enabled betas when adding it (see [beta headers](https://platform.claude.com/docs/en/api/beta-headers)).
Haiku defaults to medium effort; its existing `:thinking` alias also uses
adaptive thinking because the former fixed-budget setting returns HTTP 400.
See the [Haiku migration guide](https://platform.claude.com/docs/en/models/haiku-5-5/migration-guide). The
[Fable migration guide](https://platform.claude.com/docs/en/models/fable-5-2/migration-guide)
also describes its conversation-history restrictions. The Bedrock Haiku
`:thinking` alias uses adaptive medium thinking in
`additionalModelRequestFields`, preserving the builder's output limit. These
Converse request patches are checked locally; live two-turn acceptance remains
unverified.

The shipped-agent integration test loads both packages, checks metadata and
provider coverage, enforces Codex/OpenAI ordering and the Opus/Bedrock policy,
and exercises the production retry loop with each provider available alone.
Those tests simulate authentication failures and do not make paid model calls.

On 2026-10-29, live two-turn checks with freshly built binaries confirmed tool
calls and result continuation for GLM 5.3 through the package's OpenAI-compatible
Bedrock client and for Argon through the native Gemini streaming client. Argon
also returned streamed thoughts. The generic reasoning probe requires Converse
for Bedrock, so its GLM verdict is a protocol mismatch; the Chat Completions
trace was checked separately for high effort, the matching tool-call/result ID,
and terminal `tool_calls` then `stop` events. This does not validate Converse
for GLM 5.3 or account entitlements other than the credentials used for the check.

On 2026-11-22, the same two-turn check with freshly built binaries confirmed
tool calls and result continuation for GPT-6.2 Sol and GPT-6.2 Astra at maximum
effort through the OpenAI API, and for Gemini 4 Hydrogen, Neon and Carbon
through the native Gemini streaming client. Hydrogen and Neon returned streamed
thoughts; Carbon and the two OpenAI models returned none in this short exchange.
In one of four Carbon runs the first request timed out after 120 seconds without
a response and the retry succeeded. Fable 5.2 at maximum effort passed the same
exchange through the Claude API and returned streamed thoughts; the probe script
reads the Messages wire format as of this change. The Codex routes have local
catalog and request-patch tests but no live check, because the Codex
subscription used had reached its usage limit.

On the same date, Luna through Codex and Gemini 3.5 Flash-Lite were compared with
the shipped developer, researcher and planner compactor prompts. Each received
the same synthetic 32K-character transcript with 130 exploration exchanges and
ten exact identifiers/commands/errors to preserve. Luna retained 10/10, 10/10 and
9/10 respectively; Flash-Lite retained 10/10, 4/10 and 10/10. Both preserved the
main decisions, pending work and constraints. Luna took 7.6–11.1 seconds versus
3.6–4.0 seconds for Flash-Lite. This was one run per prompt/model, not a real-session
or near-context-limit benchmark; Luna still omitted a path in the planner case.
Direct Z.AI and MiniMax routes have local request/replay coverage but no live
acceptance claim from this evaluation.
