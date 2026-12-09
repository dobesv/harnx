# Provider implementation and schemas

[Documentation](../README.md) · [Contributor guide](README.md)

Add providers and preserve reasoning signatures, TLS, and schemas.

### Reasoning-signature compatibility across providers (issue #1804)

Each provider has its own opaque reasoning-signature format:
- **Anthropic**: `thinking` block `signature` (also used by Bedrock Claude)
- **Gemini**: `functionCall` part `thoughtSignature`
- **OpenAI**: `reasoning` item `encrypted_content` (shared by codex)

These formats are **not interchangeable**. Replaying a signature to an incompatible provider
causes HTTP 400, which halts fallback (400 is non-retryable). The fix added
`reasoning_provenance: Option<ReasoningProvenance>` to `ToolCall`
(`harnx-core/src/tool.rs`), tagging each signature with its producing protocol and model.

Compatibility rules (verified in `ToolCall::compatible_signature`):
- **OpenAI**: fail-closed on model identity — `encrypted_content` is bound to both org and model.
  Same-protocol, different-model → incompatible.
- **Anthropic/Gemini**: protocol must match; model binding is not enforced.

Import handling when signature is incompatible or unknown (legacy sessions lack provenance):
- **Gemini**: first `functionCall` of each step must carry `thoughtSignature`. Use placeholder
  `"skip_thought_signature_validator"` for imported/unknown history (per Google docs). Thought text parts (`{"text": "...", "thought": true}`) are routed to thought rather than answer text; replay emits that shape, while `thoughtSignature` remains on the first `functionCall` part.
- **Anthropic**: omit the `thinking` block entirely. Missing signature → 400.
- **OpenAI**: omit the `reasoning` input item. Safe because harnx uses `function_call` with
  `call_id`, not OpenAI-internal `id`/`fc_` which would trigger reasoning-pairing validation.

Architecture: provenance-aware normalization lives in each provider's `build_body` (request-local,
never mutates stored history). Each builder calls
`tool_call.compatible_signature(dest_protocol, dest_model)` and applies destination handling.

When modifying provider client code: tag provenance at capture (streaming/non-streaming extraction), check compatibility before replay, and allocate correlation IDs for imported anonymous tool calls (Gemini doesn't return IDs; use `ToolCallIdAllocator` in each `build_body`). Do NOT add a shared pre-pass — each provider knows its own
protocol and import-handling rules.

#### Replayed reasoning across the two Bedrock clients

Replaying the previous turn's reasoning is the default, and it is load-bearing:
a model handed tool results with no record of its own thinking reads the calls
as somebody else's and narrates a session boundary. That failure is why the
echo exists, so do not strip reasoning wholesale, per provider or globally.

Which Bedrock client you configure decides whether replay happens at all, and
the two differ in more than wire format:

- `type: bedrock` speaks Converse and signs with the AWS credential chain, so
  it is the one that works with rotating credentials such as IRSA in
  Kubernetes. It replays compatible signed reasoning blocks.
- `type: openai-compatible` against `bedrock-runtime.../openai/v1`
  authenticates with a `BEDROCK_API_KEY` bearer token and cannot use the
  credential chain. GLM 5.3 replays plaintext `reasoning_content` through the
  model-specific rule in `openai/tool_replay.rs`; other models retain their
  previous history shape. This does not replay Converse signatures. Both
  shipped packages ship this client variant.

On the Converse path the replay is gated on having captured a signature, and
that gate is what keeps a hostile model safe rather than any per-model
setting. A model that returns `reasoningContent` without a signature leaves
`thought_signature` empty, `compatible_signature` returns `None`, and the
block is omitted. Kimi K3 behaves exactly that way, verified on 2026-09-20 by
tracing `HARNX_LLM_TRACE`: across a two-turn tool-calling session with the
suppression removed, harnx sent no `reasoningContent` at all.

AWS's Kimi K3 card warns that Converse answers an `InternalServerException`
when a multi-turn request carries earlier reasoning. That did not reproduce —
replaying the block by hand through the Converse API was accepted with
`stopReason: end_turn`. Treat the warning as unconfirmed for this
configuration rather than disproven; it may need a signed block, a longer
reasoning span or another region.

A model that both emits a *signed* reasoning block and rejects the replay
would defeat the signature gate and need real per-model suppression. None is
known, so none is implemented — add it when a probe finds one, not before.

Read a Bedrock model card's "Usage Considerations and Limitations" before
adopting it, and probe a *two-turn tool-calling* exchange against the client
type you actually deploy. A single-turn smoke test cannot reproduce this class
of failure, and a probe on one client type says nothing about the other.
To verify reasoning summaries, streaming, and tool replay across providers,
run the live probe script (`scripts/probe_reasoning_summaries.*`).

### Adding a Provider Client

Wire a new provider client via `register_client!` in `crates/harnx-client/src/lib.rs`:

```rust
register_client!(
    (myprovider, "myprovider", MyProviderConfig, MyProviderClient),
    // ...
);
```

This macro expands to the module declaration, config enum variant, and client registry. Then:

1. Add a config struct to `crates/harnx-core/src/provider_config/myprovider.rs` and export it in that dir's `mod.rs`. `register_client!` reads `models`, `model_catalog` and `system_prompt_prefix` off every config by field access, so all three must be present or the macro will not compile.
2. Add `ClientConfig::MyProviderConfig(_)` match arms in `lib.rs` (`effective_name`/`set_name`/`set_package`) and `crates/harnx-runtime/src/config/patches_split.rs` (`apply_client_patch`).
3. Implement `Client`:
   - Sync auth (API key): use `impl_client_trait!` macro (see `cohere.rs` for example).
   - Async per-request auth (OAuth token refresh): write a manual `impl Client` like `vertexai.rs` or `codex.rs`, running token prep at the top of each `*_inner` method.
4. For Responses API variants, key `model.endpoint()` to `"responses"` to reuse `openai_responses.rs` helpers.

Env-var field access uses `config_get_fn!` — the macro generates `${STEM}_${FIELD}` lookup where STEM is the client filename (e.g. `myprovider_api_key` → `MYPROVIDER_API_KEY`).

A client inherits catalog entries from the `models.yaml` block named by its
`model_catalog`. With that field unset the filename decides instead: the
client's own type, `openai` for `codex`, or for `openai-compatible` the first
provider whose name the filename stem starts with. That fallback predates the
field and is kept only so existing configs work — prefer `model_catalog`, and
note the filename rule is a prefix match, so it silently claims
`deepseek-proxy` for DeepSeek and leaves `aws-prod` with nothing. The
filename still drives env-var prefixes, `api_base` shortcuts and package patch
matching, which are separate lookups.

### Building a rustls ClientConfig

Never call `rustls::ClientConfig::builder()`. It resolves rustls'
*process-default* `CryptoProvider`, and this workspace compiles rustls with both
`ring` (via async-nats/tokio-rustls) and `aws-lc-rs` (via the AWS SDK's
hyper-rustls stack). Most binaries do not install a default, so that resolution
panics at runtime with "Could not automatically determine the process-level
CryptoProvider". Use `builder_with_provider(Arc::new(rustls::crypto::ring::
default_provider()))` instead.

This bites indirectly too. A dependency that builds its own config on your
behalf hits the same panic, which is why `NatsEndpoint::apply_tls_options`
(`crates/harnx-nats-common/src/connect.rs`) supplies a `tls_client_config` for
every TLS connection rather than letting async-nats construct one — including
a best-effort config for plaintext `nats://` endpoints, in case the server
demands a TLS upgrade in its INFO.

Feature unification makes this invisible to a narrow test. `harnx-nats-common`
alone resolves rustls with `ring` and cannot reproduce the ambiguity, so tests
covering it must live in a crate whose graph also pulls in the AWS SDK —
`harnx-runtime`, `harnx-worker` or `harnx`. See
`crates/harnx-runtime/tests/it/tls_client_config.rs`. Check with
`cargo tree -p <crate> -e features -i rustls`.

### Tool-call argument parsing

When a provider client parses tool-call arguments from LLM output, use this pattern:

```rust
let arguments: Value = if arguments_str.is_empty() {
    json!({})
} else {
    serde_json::from_str(arguments_str)
        .with_context(|| format!("Tool call '{name}' have non-JSON arguments '{arguments_str}'"))?
};
```

Empty string maps to `{}` (API omits arguments for no-arg calls). Non-empty malformed JSON
propagates as an error with context naming the tool and echoing the raw argument string.
This convention is consolidated across all provider parsers (`openai.rs`, `openai_responses.rs`,
`bedrock.rs`, `claude.rs`, `cohere.rs`).

### Tool parameter schemas

`ToolDeclaration.prompt` is request-only metadata. Keep canonical descriptions
and schemas lossless for CLI/script help, MCP export and argument normalization;
use `harnx_core::tool_prompt::model_tools` only for model requests and their
budget estimates. Shared Jinja instructions are assembled from the same selected
declarations (including Bash inner commands), once per server. Subagent targets
register separately but deliberately share one built-in instruction owner.
Native server wrappers and MCP bridges must preserve `instructions_template`;
render these templates with only the tool catalogs, never the agent renderer's
variables or caller principals. MCP ingress strips the native-only subagent
presentation marker. See [Shared tool instructions](../agents/tools.md#shared-tool-instructions).

`ToolDeclaration.parameters` (`harnx_core::json_schema::JsonSchema`) holds the
schema exactly as the tool declared it. When a tool registers,
`JsonSchema::from_tool_schema` drops `$schema` and inlines local `$ref`s. A
`$ref` that recurses stays, along with its definitions. Keep this copy lossless:
an earlier typed struct stripped `null` from `type` lists and dropped `$ref`,
which sent `update_plan`'s `tasks` items to every model as `{}`. Convert at the
provider boundary instead:

- **OpenAI Responses** (`openai`, `codex`): `openai_strict::strict_parameters`
  converts each schema to strict mode. Every property becomes required, and
  each optional one that doesn't already accept `null` is made to.
  `additionalProperties: false` is set on every object, unsupported annotations
  are dropped, and `oneOf` becomes `anyOf`. A schema strict mode can't express
  is sent unchanged with `strict: false`. Free-form maps, `{}`, `allOf` and
  `uniqueItems` all fall back this way. `bash_exec`/`bash_spawn` `env` and the
  fetch tools' `headers` used to be maps; they are now `{name, value}` lists so
  those tools stay strict. The reason
  is logged at debug level.
- **Gemini and Vertex** (`vertexai.rs`): the schema goes through
  `parametersJsonSchema` unchanged. The older `parameters` field only takes an
  OpenAPI-style subset.
- **Claude, Bedrock Converse and Chat Completions clients**: the schema is sent unchanged.

Never leave `strict` unset on a Responses tool. Responses then converts the
schema itself: it makes every property required without making it nullable,
and GPT models fill the optional ones with `""`, `0` or `[]`. A response
echoes `tools[].strict`, which shows whether a tool ran strict or fell back.
This was measured on 2026-10-01 against `gpt-6.1-sol` on both the API and the
Codex backend.

Strict mode has the model send `null` for every parameter it leaves out. In
`harnx-engine/src/chat_completions.rs`, `DeclaredSchemas::clean` removes a
`null` the model sent for an optional property whose schema does not accept
`null`, for every provider, before persistence and hooks. A tool that needs a
meaningful `null` must declare the property nullable (`Option<T>` in schemars
does). Any map-typed parameter loses strict mode for that whole tool, so prefer an
array of closed `{name, value}` string objects (`required: ["name", "value"]`,
`additionalProperties: false`) when strictness matters. When migrating an
existing map parameter, keep accepting the undeclared `{name: value}` map form
and `null` in a custom deserializer so replays and middleware stay compatible,
and reject duplicate names in both list and map inputs as a recoverable error
before dispatch instead of letting later entries win. Toolset servers share
`harnx_toolset_server::name_value` (`name_value_item_schema`,
`deserialize_name_value_list`, `NameValueCollector`) for this: it rejects
positional `["name", "value"]` tuples (which derived `Vec<(String, String)>` or
`Deserialize` structs accept) and keeps values out of error messages, since
header and env values are often credentials. See `env_list.rs` in
`crates/harnx-bash-tools/src/server/params/`, `params.rs`/`schema.rs` in
`crates/harnx-fetch-tools/src/server/`, or for `harnx-runtime`-internal types,
`deserialize_variables` in
`crates/harnx-runtime/src/nats_session_metadata/child_patch.rs` and
`variables_schema` in
`crates/harnx-runtime/src/nats_worker/subagent_toolset/child_metadata/schema.rs`.
`harnx-script` turns such a list into a repeated `--flag NAME=value` option.

`strict_parameters` stays `pub(crate)` in `harnx-client`. To verify from
another crate that a tool goes out strict, drive
`OpenAIClient::from_config_for_test` (with `endpoint: responses`) against a
loopback HTTP listener and assert `tools[0]["strict"] == true` and the
converted `parameters` on the captured request body (see
`responses_request_body` and `write_tool_schemas_are_sent_strict_with_metadata`
in `crates/harnx-runtime/src/nats_worker/subagent_toolset/policy_tests.rs`).
Standalone tool-server binaries that `harnx-runtime` doesn't link are guarded
the same way in
`crates/harnx-runtime/src/nats_worker/subagent_toolset/tool_server_strict_tests.rs`
via `<binary> --list-tools --format json`: `listed_tools` reuses an existing
binary in `target/debug` and builds on demand only when missing, so run
`cargo build --workspace` after changing a server's schema. Invoking
`harnx-bash-tools --list-tools` without `harnx-sandbox-exec` beside it (including
an on-demand `cargo build -p harnx-bash-tools`) requires `--no-sandbox`
(`crates/harnx-bash-tools/src/main.rs`).
