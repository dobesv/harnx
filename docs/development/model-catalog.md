# Model catalog maintenance

[Documentation](../README.md) · [Contributor guide](README.md)

Maintain weekly model refresh rules and curated exceptions.

### What the weekly models.yaml refresh does and does not maintain

`.github/workflows/update-models.yml` runs `scripts/update_models.py` against
the LiteLLM registry every Monday. Know what it does not maintain before
trusting a price or adding a model.

For each kind of model (chat, embedding, reranker) the registry lists for a
provider, the registry is the whole list. A model it stops listing, or marks
past its deprecation date, is dropped with its aliases and appears under
`removed:` in the run summary, which becomes the auto-merge pull request's
body. Hand-maintained entries survive only for providers the script doesn't
map (qianwen, zhipuai, ernie, openrouter and github; the comment above
`LITELLM_TO_HARNX_PROVIDER` says why) and for kinds the registry doesn't list
for a covered provider, such as Jina's embedding models. A kind counts as
listed even when its only entries are deprecated or are models harnx's client
can't call (`registry_kinds`). Fields in `HARNX_ONLY_FIELDS`, such as `patches`
and `require_max_tokens`, describe harnx's own request handling, are never
supplied upstream, and must stay in that list or a refresh resets them. Any new
field of that kind belongs there too.

The refresh lists only models the provider's client can call
(`client_can_call`). Vertex's client dispatches chat by model family and sends
embeddings in the text-embedding schema, so Vertex's partner models (Llama,
gpt-oss, Grok and other `-maas` entries) and multimodal embeddings stay out,
and no client without a rerank operation (Bedrock, Vertex, Gemini, Claude,
OpenAI) gets rerankers. Supporting one of those in the client means widening
`client_can_call` and the guards that mirror it,
`clients_without_rerank_list_no_rerankers` and
`vertex_lists_only_model_families_its_client_can_call`.

A provider whose LiteLLM name is missing from `LITELLM_TO_HARNX_PROVIDER`
never reaches the merge path at all: `regenerate_provider_models` copies the
existing block verbatim, so the whole provider's prices freeze. That is how
Gemini went stale when LiteLLM renamed `google_ai` to `gemini`, after which
cached-token calls recorded no cost (#2638), and how xAI went stale after
`x_ai` became `xai`. The run summary reports a mapped name that matches no
registry entry (`mapped LiteLLM providers with no registry entries: ...`), so
a rename shows up as that line; the fix is the new name in the table. A
provider that was never mapped still freezes silently.

A missing name for part of a provider deletes rather than freezes. LiteLLM
lists Cohere's chat models under `cohere_chat`, and Vertex's Gemini and
embedding models under bare keys tagged `vertex_ai-language-models` and
`vertex_ai-embedding-models`; without those table entries the refresh drops
them as unlisted. Its modes are the registry's too: rerankers are `rerank`,
which the catalog stores as type `reranker`. Before accepting a removal, check
that the registry stopped listing the model rather than listing it under a
name or mode the script doesn't read.

When a removal is intentional, search for the exact ID in tests as well as
agent files. The workflow runs only `models_yaml_patches` after generation.
An Argon assertion there blocked the refresh, while GPT-5 fixtures in client
and runtime tests broke CI on an earlier refresh (#3496). Run affected tests
against the full refresh before narrowing the diff. For config tests, declare
a local model. For catalog inheritance, select a model by the capability the
test exercises.

A model the registry adds starts with no `patches`, because only an existing
entry has any to carry over. The refresh gives new models the patches harnx
needs: `scripts/model_variants.py` adds `includeThoughts` to Gemini thinking
models, and `scripts/update_models.py` asks OpenAI Responses models the
registry marks `supports_reasoning` for `reasoning.summary`. The workflow runs
the shipped-patch guard (`crates/harnx-client/tests/it/models_yaml_patches.rs`)
before it opens its auto-merge pull request, so a model the rules miss fails
the job instead (the Gemini and OpenAI checks report `<model> is missing its
catalog patch`) and no pull request appears. For Gemini, extend the rule
rather than patching the catalog by hand, which only lasts until the registry
adds the next such model. An OpenAI failure means a Responses model has no
reasoning patch, usually because the registry doesn't mark it
`supports_reasoning`: give it a curated patch if it reasons, or add it to the
guard's `openai_model_without_reasoning` if it doesn't.

Those two patches are all a new model gets. Effort aliases, the removal of
sampling parameters and Gemini 4's per-request output limit are lists of model
names in `scripts/model_variants.py` (`OPENAI_EFFORT_VARIANTS`,
`apply_openai_base_patches`, `GEMINI_4_REQUEST_PATCHES`), and no guard fails
for a model missing from them. GPT-6.2 arrived without `:high` and `:max`
aliases, and Gemini 4 Carbon with its whole 1,048,576-token window as its
output limit. Read a new model's catalog entry before an agent selects it.
`gemini-helium` has no numeric version for `gemini_version` to parse. Check
both the generator and the Rust guard when a new naming scheme appears, or
both can silently skip a thinking model.

Claude thinking aliases come from the registry's flags rather than model
names. `ThinkingSupport.from_registry` (`scripts/model_variants.py`) reads
`supports_adaptive_thinking`, `supports_legacy_thinking` (a fixed
`budget_tokens` is still accepted), `supports_reasoning` and the
`supports_{xhigh,max}_reasoning_effort` flags. A model that accepts a budget
keeps a fixed-budget `:thinking`. One that accepts only adaptive thinking gets
it on the base model and on `:thinking` (Bedrock: `:thinking` only), at the
model's own default effort, plus `:xhigh` and `:max` on the Claude API and
Vertex where flagged. The one per-model rule left is
`uses_thinking_binding_controls`, because the registry doesn't say which
models check replayed thinking. The guard names the adaptive-only families
itself (`claude_is_adaptive_only`), so an entry that loses its adaptive flag
fails the job with `sends a fixed thinking budget, which it rejects` instead of
shipping an alias that always returns 400. Check the model card, then correct
the guard or wait for the registry rather than patching the catalog.

LiteLLM records a capability only where it holds, so an omission is silence
rather than a denial. `CURATED_CAPABILITY_FLAGS` lets a curated `true` survive
a refresh that says nothing; a refresh can still switch one on. Without it,
Llama 4 on Bedrock quietly loses `supports_vision` and starts refusing images.

Vendor prefixes are deliberately not allowlisted. Screening Bedrock ids on
shape instead is what keeps each vendor AWS adds from being dropped until
someone edits the script.

The registry is unreliable for Bedrock in particular, and its errors run in
the dangerous direction — it put GLM 4.7 Flash's 4K output ceiling at 128K and
MiniMax M2.5's 196K context at 1M, either of which has harnx ask for more than
the model accepts. `BEDROCK_CARD_CORRECTIONS` pins such values against the AWS
model card; add an entry with the card name in a comment, and delete it once
upstream agrees. Verify a Bedrock model's limits against its card rather than
trusting a refresh, and see issue #2025 for reconciling the catalog against
`ListFoundationModels`.

The script rewrites `crates/harnx/models.yaml` in place from the live
registry — there is no dry-run or output-path option. Running it locally to
refresh one provider also imports every other provider's current upstream
drift, which does not belong in a scoped changeset. After a scoped refresh,
take `HEAD:crates/harnx/models.yaml`, splice in only the `provider:` block
you meant to change, and confirm `git diff` touches that block alone.

To apply a new rule in `scripts/model_variants.py` without the registry, load
the catalog with `load_existing_data`, pass a provider's own models (minus
those `is_generated_variant_name` matches) to `regenerate_provider_models` as
the fetched set, and write the result with `render_models_yaml`. Rendering
every provider unchanged reproduces the file byte for byte, so the diff shows
only what the rule changed. This works for OpenAI and Gemini. Claude's thinking
aliases need the registry's flags, which the catalog doesn't store, so a Claude
provider regenerated this way loses them.
